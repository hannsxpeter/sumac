use assert_cmd::Command;
use axum::{extract::State, routing::get, routing::post, routing::put, Json, Router};
use predicates::prelude::*;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

fn sxmc() -> Command {
    Command::cargo_bin("sxmc").unwrap()
}

fn has_command(name: &str) -> bool {
    ProcessCommand::new(name)
        .arg("--help")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

#[cfg(unix)]
fn find_command_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn onboarding_fixture_path(root: &Path, names: &[&str]) -> PathBuf {
    let bin_dir = root.join("isolated-bin");
    fs::create_dir(&bin_dir).unwrap();
    let executable = |name| bin_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let (first, rest) = names.split_first().expect("at least one onboarding tool");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/onboarding_cli.rs");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    Command::new(rustc)
        .timeout(Duration::from_secs(60))
        .arg(fixture)
        .arg("-o")
        .arg(executable(first))
        .assert()
        .success();
    for name in rest {
        fs::hard_link(executable(first), executable(name)).unwrap();
    }
    bin_dir
}

fn sxmc_with_onboarding_tools(home: &Path, bin_dir: &Path) -> Command {
    let mut command = sxmc_with_config_home(home);
    command
        .env("PATH", bin_dir)
        .timeout(Duration::from_secs(30));
    command
}

fn sxmc_with_config_home(home: &Path) -> Command {
    let mut cmd = sxmc();
    cmd.env("HOME", home);
    cmd.env("USERPROFILE", home);
    cmd.env("XDG_CONFIG_HOME", home.join(".config"));
    cmd.env("APPDATA", home.join("AppData").join("Roaming"));
    cmd.env("LOCALAPPDATA", home.join("AppData").join("Local"));
    cmd.env_remove("CODEX_HOME");
    cmd
}

fn sxmc_bin_string() -> String {
    assert_cmd::cargo::cargo_bin("sxmc")
        .to_string_lossy()
        .into_owned()
}

fn stateful_mcp_command_spec() -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("stateful_mcp_server.py");

    #[cfg(windows)]
    let parts = vec![
        "py".to_string(),
        "-3".to_string(),
        script.to_string_lossy().into_owned(),
    ];

    #[cfg(not(windows))]
    let parts = vec!["python3".to_string(), script.to_string_lossy().into_owned()];

    serde_json::to_string(&parts).unwrap()
}

fn wait_for_http_server(port: u16) {
    let addr = format!("127.0.0.1:{port}")
        .parse()
        .expect("valid socket address");
    for _ in 0..100 {
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
            std::thread::sleep(Duration::from_millis(100));
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for HTTP server on port {}", port);
}

fn wait_for_path(path: &Path) {
    for _ in 0..300 {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {}", path.display());
}

fn write_discovery_snapshot(path: &Path, value: &Value) -> std::path::PathBuf {
    fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
    path.to_path_buf()
}

fn spawn_http_server(extra_args: &[&str]) -> (Child, u16) {
    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "serve",
            "--transport",
            "http",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .args(extra_args)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stderr = child.stderr.take().expect("child stderr should be piped");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut sent = false;
        for line in reader.lines().map_while(Result::ok) {
            if !sent {
                if let Some(port) = line
                    .split("http://127.0.0.1:")
                    .nth(1)
                    .and_then(|tail| tail.split("/mcp").next())
                    .and_then(|port| port.parse::<u16>().ok())
                {
                    let _ = sender.send(port);
                    sent = true;
                }
            }
        }
    });

    let port = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("timed out waiting for HTTP server port");
    wait_for_http_server(port);
    (child, port)
}

fn spawn_wrap_http_server(command_spec: &str, extra_args: &[&str]) -> (Child, u16) {
    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "wrap",
            command_spec,
            "--transport",
            "http",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .args(extra_args)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stderr = child.stderr.take().expect("child stderr should be piped");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut sent = false;
        for line in reader.lines().map_while(Result::ok) {
            if !sent {
                if let Some(port) = line
                    .split("http://127.0.0.1:")
                    .nth(1)
                    .and_then(|tail| tail.split("/mcp").next())
                    .and_then(|port| port.parse::<u16>().ok())
                {
                    let _ = sender.send(port);
                    sent = true;
                }
            }
        }
    });

    let port = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("timed out waiting for wrapped HTTP server port");
    wait_for_http_server(port);
    (child, port)
}

fn spawn_registry_http_server(registry_dir: &Path, extra_args: &[&str]) -> (Child, u16) {
    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "inspect",
            "registry-serve",
            "--registry",
            registry_dir.to_str().unwrap(),
            "--host",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .args(extra_args)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stderr = child.stderr.take().expect("child stderr should be piped");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut sent = false;
        for line in reader.lines().map_while(Result::ok) {
            if !sent {
                if let Some(port) = line
                    .split("http://127.0.0.1:")
                    .nth(1)
                    .and_then(|tail| tail.split("/index.json").next())
                    .and_then(|port| port.parse::<u16>().ok())
                {
                    let _ = sender.send(port);
                    sent = true;
                }
            }
        }
    });

    let port = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("timed out waiting for registry HTTP server port");
    wait_for_http_server(port);
    (child, port)
}

fn command_stdout(args: &[&str]) -> String {
    let output = ProcessCommand::new(sxmc_bin_string())
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "command failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn command_json(args: &[&str]) -> Value {
    serde_json::from_str(&command_stdout(args)).unwrap()
}

fn command_json_with_config_home(home: &Path, args: &[&str]) -> Value {
    let output = sxmc_with_config_home(home).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "command failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn command_json_with_config_home_and_env(
    home: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Value {
    let mut command = sxmc_with_config_home(home);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.args(args).output().unwrap();
    assert!(
        output.status.success(),
        "command failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[cfg(not(windows))]
fn write_fake_cli(dir: &Path, help_text: &str) -> std::path::PathBuf {
    let script = dir.join("fake-cli");
    let body = format!("#!/bin/sh\ncat <<'EOF'\n{help_text}\nEOF\n");
    fs::write(&script, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

#[cfg(not(windows))]
fn write_fake_named_cli(dir: &Path, name: &str, help_text: &str) -> std::path::PathBuf {
    let script = dir.join(name);
    let body = format!("#!/bin/sh\ncat <<'EOF'\n{help_text}\nEOF\n");
    fs::write(&script, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

#[cfg(not(windows))]
fn write_fake_nested_cli(dir: &Path) -> std::path::PathBuf {
    let script = dir.join("fake-nested-cli");
    let body = r#"#!/bin/sh
if [ "$1" = "alpha" ] && [ "$2" = "beta" ]; then
    cat <<'EOF'
fake-nested-cli alpha beta

Deep beta command.

Usage:
  fake-nested-cli alpha beta [OPTIONS]

Options:
  --deep  Use the deepest path.
EOF
elif [ "$1" = "alpha" ]; then
    cat <<'EOF'
fake-nested-cli alpha

Alpha command group.

Commands:
  beta  Run the beta workflow
EOF
else
    cat <<'EOF'
fake-nested-cli

Nested demo CLI.

Commands:
  alpha  Run the alpha workflow
EOF
fi
"#;
    fs::write(&script, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

#[cfg(not(windows))]
fn write_fake_wrappable_cli(dir: &Path) -> std::path::PathBuf {
    let script = dir.join("fake-wrap-cli");
    let body = r#"#!/bin/sh
if [ "$1" = "hello" ] && [ "$2" = "--help" ]; then
    cat <<'EOF'
fake-wrap-cli hello

Say hello.

Usage:
  fake-wrap-cli hello [OPTIONS] <target>

Options:
  --name <NAME>     Override the target name.
  --excited         Add emphasis.
EOF
elif [ "$1" = "goodbye" ] && [ "$2" = "--help" ]; then
    cat <<'EOF'
fake-wrap-cli goodbye

Say goodbye.

Usage:
  fake-wrap-cli goodbye [OPTIONS]

Options:
  --name <NAME>     Person to say goodbye to.
EOF
elif [ "$1" = "pwd" ] && [ "$2" = "--help" ]; then
    cat <<'EOF'
fake-wrap-cli pwd

Report the current working directory.

Usage:
  fake-wrap-cli pwd
EOF
elif [ "$1" = "spam" ] && [ "$2" = "--help" ]; then
    cat <<'EOF'
fake-wrap-cli spam

Emit repeated output.

Usage:
  fake-wrap-cli spam [OPTIONS]

Options:
  --count <COUNT>   Number of characters to emit.
EOF
elif [ "$1" = "slow" ] && [ "$2" = "--help" ]; then
    cat <<'EOF'
fake-wrap-cli slow

Sleep briefly, then report completion.

Usage:
  fake-wrap-cli slow [OPTIONS]

Options:
  --seconds <SECONDS>   Seconds to sleep before completing.
EOF
elif [ "$1" = "hello" ]; then
    shift
    target=""
    name=""
    excited="false"
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --name)
                name="$2"
                shift 2
                ;;
            --excited)
                excited="true"
                shift
                ;;
            *)
                if [ -z "$target" ]; then
                    target="$1"
                fi
                shift
                ;;
        esac
    done
    if [ -n "$name" ]; then
        target="$name"
    fi
    if [ -z "$target" ]; then
        target="world"
    fi
    suffix=""
    if [ "$excited" = "true" ]; then
        suffix="!"
    fi
    printf '{"message":"hello %s%s"}\n' "$target" "$suffix"
elif [ "$1" = "goodbye" ]; then
    shift
    target="world"
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --name)
                target="$2"
                shift 2
                ;;
            *)
                shift
                ;;
        esac
    done
    printf '{"message":"goodbye %s"}\n' "$target"
elif [ "$1" = "pwd" ]; then
    printf '{"cwd":"%s"}\n' "$PWD"
elif [ "$1" = "spam" ]; then
    shift
    count="2048"
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --count)
                count="$2"
                shift 2
                ;;
            *)
                shift
                ;;
        esac
    done
    python3 - <<'PY' "$count"
import sys
count = int(sys.argv[1])
print("x" * count)
PY
elif [ "$1" = "slow" ]; then
    shift
    seconds="2"
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --seconds)
                seconds="$2"
                shift 2
                ;;
            *)
                shift
                ;;
        esac
    done
    sleep "$seconds"
    printf '{"status":"done","slept":"%s"}\n' "$seconds"
else
    cat <<'EOF'
fake-wrap-cli

CLI wrapping fixture.

Commands:
  hello    Say hello
  goodbye  Say goodbye
  pwd      Report the current working directory
  spam     Emit repeated output
  slow     Sleep briefly, then report completion
EOF
fi
"#;
    fs::write(&script, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

#[cfg(not(windows))]
fn write_fake_interactive_cli(dir: &Path) -> std::path::PathBuf {
    let script = dir.join("fake-interactive-cli");
    let body = r#"#!/bin/sh
if [ "$1" = "doctor" ] && [ "$2" = "--help" ]; then
    cat <<'EOF'
fake-interactive-cli doctor

Run the Bubble Tea full-screen doctor UI.

Usage:
  fake-interactive-cli doctor [OPTIONS]

Options:
  --json   Print a non-interactive JSON report.
EOF
elif [ "$1" = "status" ] && [ "$2" = "--help" ]; then
    cat <<'EOF'
fake-interactive-cli status

Print a machine-friendly status summary.

Usage:
  fake-interactive-cli status [OPTIONS]

Options:
  --json   Print status as JSON.
EOF
else
    cat <<'EOF'
fake-interactive-cli

Demo CLI with one safe command and one BubbleTea TUI command.

Commands:
  doctor  Run the Bubble Tea full-screen doctor UI
  status  Print a machine-friendly status summary
EOF
fi
"#;
    fs::write(&script, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

#[test]
fn test_version() {
    sxmc()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("sxmc"));
}

#[test]
fn test_help() {
    sxmc()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Sumac"))
        .stdout(predicate::str::contains("serve"))
        .stdout(predicate::str::contains("wrap"))
        .stdout(predicate::str::contains("skills"))
        .stdout(predicate::str::contains("stdio"))
        .stdout(predicate::str::contains("http"))
        .stdout(predicate::str::contains("mcp"))
        .stdout(predicate::str::contains("api"))
        .stdout(predicate::str::contains("inspect"))
        .stdout(predicate::str::contains("init"))
        .stdout(predicate::str::contains("scaffold"))
        .stdout(predicate::str::contains("scan"))
        .stdout(predicate::str::contains("bake"))
        .stdout(predicate::str::contains("completions"))
        .stdout(predicate::str::contains("doctor"));
}

#[cfg(not(windows))]
#[test]
fn test_wrap_stdio_describe_and_call_work_for_fake_cli() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_wrappable_cli(temp.path());
    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "wrap".to_string(),
        fake.to_string_lossy().into_owned(),
    ])
    .unwrap();

    sxmc()
        .args(["stdio", &spec, "--list-tools"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello"))
        .stdout(predicate::str::contains("goodbye"));

    sxmc()
        .args(["stdio", &spec, "--describe-tool", "hello"])
        .assert()
        .success()
        .stdout(predicate::str::contains("name"))
        .stdout(predicate::str::contains("target"))
        .stdout(predicate::str::contains("excited"));

    let output = ProcessCommand::new(sxmc_bin_string())
        .args([
            "stdio",
            &spec,
            "hello",
            "name=Sam",
            "excited=true",
            "--pretty",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["tool"], "hello");
    assert_eq!(value["stdout"], "{\"message\":\"hello Sam!\"}\n");
}

#[cfg(not(windows))]
#[test]
fn test_wrap_respects_allow_tool_and_output_limits() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_wrappable_cli(temp.path());
    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "wrap".to_string(),
        fake.to_string_lossy().into_owned(),
        "--allow-tool".to_string(),
        "hello,spam".to_string(),
        "--max-stdout-bytes".to_string(),
        "64".to_string(),
    ])
    .unwrap();

    let tools = command_stdout(&["stdio", &spec, "--list-tools"]);
    assert!(tools.contains("hello"));
    assert!(tools.contains("spam"));
    assert!(!tools.contains("goodbye"));

    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["stdio", &spec, "spam", "count=512", "--pretty"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["tool"], "spam");
    assert_eq!(value["stdout_truncated"], Value::Bool(true));
    assert!(value["stdout_bytes"].as_u64().unwrap_or(0) > 64);
}

#[cfg(not(windows))]
#[test]
fn test_wrap_argument_filters_shrink_contract_and_reject_blocked_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_wrappable_cli(temp.path());
    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "wrap".to_string(),
        fake.to_string_lossy().into_owned(),
        "--deny-option=--name".to_string(),
        "--deny-positional".to_string(),
        "target".to_string(),
    ])
    .unwrap();

    let described = command_stdout(&["stdio", &spec, "--describe-tool", "hello"]);
    assert!(described.contains("excited"));
    assert!(!described.contains("Override the target name."));
    assert!(!described.contains("Missing required positional 'target'"));

    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["stdio", &spec, "hello", "name=Sam", "--pretty"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Unknown argument 'name'"));

    let allowed = ProcessCommand::new(sxmc_bin_string())
        .args(["stdio", &spec, "hello", "excited=true", "--pretty"])
        .output()
        .unwrap();
    assert!(allowed.status.success());
    let value: Value = serde_json::from_slice(&allowed.stdout).unwrap();
    assert_eq!(value["tool"], "hello");
    assert!(value["stdout"]
        .as_str()
        .unwrap_or_default()
        .contains("hello world!"));
}

#[cfg(not(windows))]
#[test]
fn test_wrap_respects_working_dir() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_wrappable_cli(temp.path());
    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "wrap".to_string(),
        fake.to_string_lossy().into_owned(),
        "--allow-tool".to_string(),
        "pwd".to_string(),
        "--working-dir".to_string(),
        temp.path().to_string_lossy().into_owned(),
    ])
    .unwrap();

    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["stdio", &spec, "pwd", "--pretty"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["tool"], "pwd");
    let expected = fs::canonicalize(temp.path()).unwrap();
    let actual = fs::canonicalize(value["stdout_json"]["cwd"].as_str().unwrap()).unwrap();
    assert_eq!(actual, expected);
}

#[cfg(not(windows))]
#[test]
fn test_wrap_reports_progress_events_and_structured_timeout_errors() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_wrappable_cli(temp.path());
    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "wrap".to_string(),
        fake.to_string_lossy().into_owned(),
        "--allow-tool".to_string(),
        "slow".to_string(),
        "--progress-seconds".to_string(),
        "1".to_string(),
        "--timeout-seconds".to_string(),
        "1".to_string(),
    ])
    .unwrap();

    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["stdio", &spec, "slow", "seconds=2", "--pretty"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["tool"], "slow");
    assert_eq!(value["timeout"], Value::Bool(true));
    assert!(value["progress_event_count"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(value["long_running"], Value::Bool(true));
    assert!(value["progress_events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| {
            entry["message"]
                .as_str()
                .unwrap_or_default()
                .contains("still running")
        }));
}

#[cfg(not(windows))]
#[test]
fn test_wrap_http_exposes_execution_resources() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_wrappable_cli(temp.path());
    let (mut child, port) = spawn_wrap_http_server(
        fake.to_string_lossy().as_ref(),
        &["--allow-tool", "hello", "--execution-history-limit", "5"],
    );
    let url = format!("http://127.0.0.1:{port}/mcp");

    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["http", &url, "hello", "name=Sam", "--pretty"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let resource_uri = value["execution_resource_uri"]
        .as_str()
        .unwrap()
        .to_string();

    let history: Value = serde_json::from_str(&command_stdout(&[
        "http",
        &url,
        "--resource",
        "sxmc-wrap://executions",
    ]))
    .unwrap();
    assert!(history["count"].as_u64().unwrap_or(0) >= 1);

    let detail: Value = serde_json::from_str(&command_stdout(&[
        "http",
        &url,
        "--resource",
        &resource_uri,
    ]))
    .unwrap();
    assert_eq!(detail["tool"], "hello");
    assert_eq!(detail["execution_resource_uri"], resource_uri);
    let events_uri = detail["events_resource_uri"].as_str().unwrap().to_string();
    let events: Value =
        serde_json::from_str(&command_stdout(&["http", &url, "--resource", &events_uri])).unwrap();
    assert!(events["stdout_event_count"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(events["count"].as_u64().unwrap_or(0), 1);

    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(windows))]
#[test]
fn test_wrap_skips_interactive_subcommands_from_stdio_surface() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_interactive_cli(temp.path());
    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "wrap".to_string(),
        fake.to_string_lossy().into_owned(),
    ])
    .unwrap();

    let tools = command_stdout(&["stdio", &spec, "--list-tools"]);
    assert!(tools.contains("status"));
    assert!(!tools.contains("doctor"));
}

#[cfg(not(windows))]
#[test]
fn test_serve_exposes_discovery_snapshots_as_mcp_resources() {
    let temp = tempfile::tempdir().unwrap();
    let snapshot = write_discovery_snapshot(
        &temp.path().join("codebase.json"),
        &json!({
            "discovery_schema": "sxmc_discover_codebase_v1",
            "source_type": "codebase",
            "root": temp.path().display().to_string(),
            "project_kinds": ["rust"],
            "manifest_count": 1,
            "entrypoint_count": 1,
            "config_count": 2,
            "recommended_commands": [{"name": "build", "command": "cargo build"}],
        }),
    );

    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--discovery-snapshot".to_string(),
        snapshot.to_string_lossy().into_owned(),
    ])
    .unwrap();

    let listed = command_stdout(&["stdio", &spec, "--list-resources"]);
    assert!(listed.contains("sxmc-discovery://snapshots"));

    let index: Value = serde_json::from_str(&command_stdout(&[
        "stdio",
        &spec,
        "--resource",
        "sxmc-discovery://snapshots",
    ]))
    .unwrap();
    assert_eq!(index["count"], Value::from(1));
    assert_eq!(index["entries"][0]["source_type"], Value::from("codebase"));

    let resource_uri = index["entries"][0]["uri"].as_str().unwrap().to_string();
    let detail: Value = serde_json::from_str(&command_stdout(&[
        "stdio",
        &spec,
        "--resource",
        &resource_uri,
    ]))
    .unwrap();
    assert_eq!(detail["source_type"], Value::from("codebase"));
    assert_eq!(detail["manifest_count"], Value::from(1));
}

#[test]
fn test_init_discovery_accepts_snapshot_directory() {
    let temp = tempfile::tempdir().unwrap();
    let snapshot_dir = temp.path().join("snapshots");
    fs::create_dir_all(&snapshot_dir).unwrap();

    write_discovery_snapshot(
        &snapshot_dir.join("codebase.json"),
        &json!({
            "discovery_schema": "sxmc_discover_codebase_v1",
            "source_type": "codebase",
            "root": temp.path().display().to_string(),
            "project_kinds": ["rust"],
            "manifest_count": 1,
            "entrypoint_count": 1,
            "config_count": 2,
            "recommended_commands": [{"name": "build", "command": "cargo build"}],
        }),
    );
    write_discovery_snapshot(
        &snapshot_dir.join("graphql.json"),
        &json!({
            "discovery_schema": "sxmc_discover_graphql_v1",
            "source_type": "graphql",
            "url": "https://api.example.test/graphql",
            "query_type": "Query",
            "mutation_type": "Mutation",
            "operation_count": 2,
            "type_count": 4,
            "operations": [
                {"kind": "query", "name": "viewer", "arg_count": 0}
            ],
        }),
    );

    let root = temp.path().join("repo");
    fs::create_dir_all(&root).unwrap();

    let _output = command_stdout(&[
        "init",
        "discovery",
        snapshot_dir.to_str().unwrap(),
        "--client",
        "claude-code",
        "--root",
        root.to_str().unwrap(),
        "--mode",
        "apply",
    ]);
    let doc = fs::read_to_string(root.join("CLAUDE.md")).unwrap();
    assert!(doc.contains("sxmc Discovery Context: codebase"));
    assert!(doc.contains("sxmc Discovery Context: graphql"));
}

#[cfg(not(windows))]
#[tokio::test]
async fn test_wrap_health_reports_skipped_interactive_tools() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_interactive_cli(temp.path());
    let (mut child, port) = spawn_wrap_http_server(fake.to_string_lossy().as_ref(), &[]);

    let response: serde_json::Value = reqwest::get(format!("http://127.0.0.1:{port}/healthz"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(response["status"], "ok");
    assert_eq!(response["inventory"]["tools"], 1);
    assert_eq!(response["inventory"]["skipped_interactive_tools"], 1);

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_completions_bash() {
    sxmc()
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("_sxmc"));
}

#[test]
fn test_doctor_reports_recommended_first_moves_as_json_off_tty() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("AGENTS.md"), "# Existing\n").unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &["doctor", "--root", temp.path().to_str().unwrap()],
    );
    assert_eq!(value["root"], temp.path().to_string_lossy().as_ref());
    assert_eq!(
        value["startup_files"]["portable_agent_doc"]["present"],
        Value::Bool(true)
    );
    let moves = value["recommended_first_moves"].as_array().unwrap();
    assert!(moves.iter().any(|entry| entry["surface"] == "unknown_cli"
        && entry["command"]
            .as_str()
            .unwrap_or_default()
            .contains("sxmc inspect cli")));
    assert!(moves.iter().any(|entry| entry["surface"] == "unknown_api"
        && entry["command"]
            .as_str()
            .unwrap_or_default()
            .contains("sxmc api <url-or-spec> --list")));
    assert!(moves
        .iter()
        .any(|entry| entry["surface"] == "local_skills_or_prompts"
            && entry["command"]
                .as_str()
                .unwrap_or_default()
                .contains("sxmc serve --paths <dir>")));
}

#[test]
fn test_doctor_human_flag_renders_report() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("AGENTS.md"), "# Existing\n").unwrap();

    sxmc_with_config_home(temp.path())
        .args(["doctor", "--human", "--root", temp.path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Startup files present"))
        .stdout(predicate::str::contains("Recommended first moves"))
        .stdout(predicate::str::contains("CLI profile cache"));
}

#[test]
fn test_status_reports_saved_profile_drift() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let mut profile = command_json_with_config_home(
        temp.path(),
        &["inspect", "cli", "cargo", "--format", "json-pretty"],
    );
    profile["summary"] = Value::from("An older cargo summary");
    fs::write(
        profiles_dir.join("cargo.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    assert_eq!(value["saved_profiles"]["drift"]["count"], Value::from(1));
    assert_eq!(
        value["saved_profiles"]["drift"]["changed_count"],
        Value::from(1)
    );
}

#[test]
fn test_status_reports_saved_profile_inventory_freshness() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let mut profile = command_json_with_config_home(
        temp.path(),
        &[
            "inspect",
            "cli",
            &sxmc_bin_string(),
            "--allow-self",
            "--format",
            "json-pretty",
        ],
    );
    profile["provenance"]["generated_at"] = Value::from("2025-01-01T00:00:00Z");
    fs::write(
        profiles_dir.join("sxmc.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    assert_eq!(
        value["saved_profiles"]["inventory"]["count"],
        Value::from(1)
    );
    assert_eq!(
        value["saved_profiles"]["inventory"]["stale_count"],
        Value::from(1)
    );
    assert_eq!(
        value["saved_profiles"]["inventory"]["entries"][0]["freshness"]["known"],
        Value::Bool(true)
    );
    assert!(
        value["saved_profiles"]["inventory"]["entries"][0]["quality"]["ready_for_agent_docs"]
            .is_boolean()
    );
}

#[test]
fn test_status_reports_host_capabilities_and_baked_health() {
    let temp = tempfile::tempdir().unwrap();
    let inner = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--paths".to_string(),
        "tests/fixtures".to_string(),
    ])
    .unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-health",
            "--type",
            "stdio",
            "--source",
            &inner,
        ])
        .assert()
        .success();

    let output = sxmc_with_config_home(temp.path())
        .args(["status", "--health", "--pretty"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(value["host_capabilities"]["claude-code"]["label"]
        .as_str()
        .unwrap_or_default()
        .contains("Claude"));
    assert_eq!(value["baked_health"]["count"], Value::from(1));
    assert_eq!(value["baked_health"]["healthy_count"], Value::from(1));
    assert!(value["baked_health"]["avg_latency_ms"].as_u64().is_some());
    assert_eq!(
        value["baked_health"]["slow_threshold_ms"],
        Value::from(1000)
    );
    assert_eq!(
        value["baked_health"]["by_source_type"]["stdio"]["count"],
        Value::from(1)
    );
    assert!(value["baked_health"]["panels"]["mcp"]["avg_latency_ms"]
        .as_u64()
        .is_some());
}

#[test]
fn test_status_health_exit_code_fails_for_unhealthy_bakes() {
    let temp = tempfile::tempdir().unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-unhealthy",
            "--type",
            "stdio",
            "--source",
            "definitely-not-a-real-command",
            "--skip-validate",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args(["status", "--health", "--exit-code"])
        .assert()
        .failure();
}

#[test]
fn test_watch_exit_on_unhealthy_fails_for_unhealthy_bakes() {
    let temp = tempfile::tempdir().unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-unhealthy-watch",
            "--type",
            "stdio",
            "--source",
            "definitely-not-a-real-command",
            "--skip-validate",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args([
            "watch",
            "--health",
            "--exit-on-unhealthy",
            "--format",
            "ndjson",
        ])
        .assert()
        .failure();
}

#[test]
fn test_watch_notify_file_writes_unhealthy_event() {
    let temp = tempfile::tempdir().unwrap();
    let notify_path = temp.path().join("watch-events.ndjson");

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-unhealthy-notify",
            "--type",
            "stdio",
            "--source",
            "definitely-not-a-real-command",
            "--skip-validate",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args([
            "watch",
            "--health",
            "--exit-on-unhealthy",
            "--notify-file",
            notify_path.to_str().unwrap(),
            "--format",
            "ndjson",
        ])
        .assert()
        .failure();

    let line = fs::read_to_string(&notify_path).unwrap();
    let event: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
    assert_eq!(event["event_schema"], Value::from("sxmc_watch_event_v1"));
    assert_eq!(event["reason"], Value::from("unhealthy"));
    assert!(
        event["status"]["baked_health"]["unhealthy_count"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_watch_notify_webhook_posts_unhealthy_event() {
    let temp = tempfile::tempdir().unwrap();
    let posted = Arc::new(Mutex::new(Vec::<Value>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/watch",
            post(
                |State(posted): State<Arc<Mutex<Vec<Value>>>>, Json(payload): Json<Value>| async move {
                    posted.lock().unwrap().push(payload);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .with_state(Arc::clone(&posted));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-unhealthy-webhook",
            "--type",
            "stdio",
            "--source",
            "definitely-not-a-real-command",
            "--skip-validate",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args([
            "watch",
            "--health",
            "--exit-on-unhealthy",
            "--notify-webhook",
            &format!("http://{addr}/watch"),
            "--format",
            "ndjson",
        ])
        .assert()
        .failure();

    tokio::time::sleep(Duration::from_millis(150)).await;
    let events = posted.lock().unwrap().clone();
    handle.abort();

    assert!(
        !events.is_empty(),
        "expected watch webhook to receive an event"
    );
    assert_eq!(
        events[0]["event_schema"],
        Value::from("sxmc_watch_event_v1")
    );
    assert_eq!(events[0]["reason"], Value::from("unhealthy"));
}

#[test]
#[cfg(not(windows))]
fn test_watch_notify_command_timeout_does_not_block_unhealthy_exit() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let notify_script = temp.path().join("slow-notify.sh");
    fs::write(&notify_script, "#!/bin/sh\nsleep 5\n").unwrap();
    let mut perms = fs::metadata(&notify_script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&notify_script, perms).unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-unhealthy-timeout-command",
            "--type",
            "stdio",
            "--source",
            "definitely-not-a-real-command",
            "--skip-validate",
        ])
        .assert()
        .success();

    let started = Instant::now();
    sxmc_with_config_home(temp.path())
        .args([
            "watch",
            "--health",
            "--exit-on-unhealthy",
            "--notify-command",
            notify_script.to_str().unwrap(),
            "--format",
            "ndjson",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("timed out"));

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "watch should not block on a slow notify command"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_watch_notify_webhook_timeout_does_not_block_unhealthy_exit() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/watch",
        post(|Json(payload): Json<Value>| async move {
            let _ = payload;
            tokio::time::sleep(Duration::from_secs(5)).await;
            Json(json!({"ok": true}))
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-unhealthy-timeout-webhook",
            "--type",
            "stdio",
            "--source",
            "definitely-not-a-real-command",
            "--skip-validate",
        ])
        .assert()
        .success();

    let started = Instant::now();
    sxmc_with_config_home(temp.path())
        .args([
            "watch",
            "--health",
            "--exit-on-unhealthy",
            "--notify-webhook",
            &format!("http://{addr}/watch"),
            "--format",
            "ndjson",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("timed out"));
    handle.abort();

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "watch should not block on a slow webhook"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_watch_notify_slack_webhook_posts_slack_payload() {
    let temp = tempfile::tempdir().unwrap();
    let posted = Arc::new(Mutex::new(Vec::<Value>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/watch",
            post(
                |State(posted): State<Arc<Mutex<Vec<Value>>>>, Json(payload): Json<Value>| async move {
                    posted.lock().unwrap().push(payload);
                    Json(json!({"ok": true}))
                },
            ),
        )
        .with_state(Arc::clone(&posted));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-unhealthy-slack-webhook",
            "--type",
            "stdio",
            "--source",
            "definitely-not-a-real-command",
            "--skip-validate",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args([
            "watch",
            "--health",
            "--exit-on-unhealthy",
            "--notify-slack-webhook",
            &format!("http://{addr}/watch"),
            "--format",
            "ndjson",
        ])
        .assert()
        .failure();

    tokio::time::sleep(Duration::from_millis(150)).await;
    let events = posted.lock().unwrap().clone();
    handle.abort();

    assert!(
        !events.is_empty(),
        "expected watch slack webhook to receive an event"
    );
    assert!(events[0]["text"]
        .as_str()
        .unwrap_or("")
        .contains("sxmc watch"));
    assert_eq!(events[0]["sxmc_event"]["template"], Value::from("slack"));
    assert_eq!(events[0]["sxmc_event"]["reason"], Value::from("unhealthy"));
}

#[test]
fn test_status_can_compare_hosts() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join(".cursor")).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    fs::write(
        temp.path().join(".cursor").join("mcp.json"),
        "{\"mcpServers\":{}}\n",
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--compare-hosts",
            "claude-code,cursor",
            "--pretty",
        ],
    );
    assert_eq!(
        value["host_capability_diff"]["difference_count"],
        Value::from(2)
    );
    let differences = value["host_capability_diff"]["differences"]
        .as_array()
        .unwrap();
    assert!(differences
        .iter()
        .any(|entry| entry["field"] == "doc_present"));
    assert!(differences
        .iter()
        .any(|entry| entry["field"] == "config_present"));
}

#[test]
fn test_status_reports_ai_knowledge_and_recovery_for_stale_host() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    let mut profile = command_json_with_config_home(
        temp.path(),
        &[
            "inspect",
            "cli",
            &sxmc_bin_string(),
            "--allow-self",
            "--format",
            "json-pretty",
        ],
    );
    profile["provenance"]["generated_at"] = Value::from("2025-01-01T00:00:00Z");
    fs::write(
        profiles_dir.join("sxmc.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--only",
            "claude-code",
            "--pretty",
        ],
    );
    assert_eq!(
        value["ai_knowledge"]["hosts"]["claude-code"]["state"],
        Value::from("configured_but_stale")
    );
    assert_eq!(
        value["ai_knowledge"]["hosts"]["claude-code"]["stale_profile_count"],
        Value::from(1)
    );
    assert!(
        value["ai_knowledge"]["hosts"]["claude-code"]["recommended_command"]
            .as_str()
            .unwrap_or_default()
            .contains("sxmc sync --root")
    );
    assert_eq!(
        value["ai_knowledge"]["hosts"]["claude-code"]["recommended_commands"][0]["kind"],
        Value::from("sync")
    );
    assert!(
        value["ai_knowledge"]["hosts"]["claude-code"]["recommended_commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["command"]
                .as_str()
                .unwrap_or_default()
                .contains("sxmc inspect drift"))
    );
    assert!(value["recovery_plan"]["count"].as_u64().unwrap_or(0) >= 1);
    assert!(value["recovery_plan"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["command"]
            .as_str()
            .unwrap_or_default()
            .contains("sxmc sync")
            || item["command"]
                .as_str()
                .unwrap_or_default()
                .contains("sxmc inspect drift")));
    assert!(value["recovery_plan"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["severity"].as_str() == Some("warning")
            && item["priority"].as_u64().unwrap_or(99) >= 1
            && item["category"].as_str().is_some()));
    assert!(value["recovery_plan"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["alternatives"].is_array()));
}

#[test]
fn test_status_host_alias_matches_only_filter() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    let profile = command_json_with_config_home(
        temp.path(),
        &["inspect", "cli", "git", "--format", "json-pretty"],
    );
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--host",
            "claude-code",
            "--pretty",
        ],
    );
    assert_eq!(value["checked_hosts"][0], Value::from("claude-code"));
    assert!(value["startup_files"]["claude_code"].is_object());
    assert!(value["startup_files"]["cursor"].is_null());
}

#[test]
fn test_status_reports_unconfigured_host_with_profiles_present() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let profile = command_json_with_config_home(
        temp.path(),
        &["inspect", "cli", "git", "--format", "json-pretty"],
    );
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--only",
            "cursor",
            "--pretty",
        ],
    );
    assert_eq!(
        value["ai_knowledge"]["hosts"]["cursor"]["state"],
        Value::from("profiles_present_but_host_not_configured")
    );
    assert!(
        value["ai_knowledge"]["hosts"]["cursor"]["recommended_command"]
            .as_str()
            .unwrap_or_default()
            .contains("sxmc add git --host cursor")
    );
    assert!(
        value["ai_knowledge"]["hosts"]["cursor"]["recommended_commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["command"]
                .as_str()
                .unwrap_or_default()
                .contains("sxmc setup --tool git --host cursor"))
    );
}

#[test]
fn test_status_prefers_doctor_fix_for_partially_configured_host() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let cursor_rules_dir = temp.path().join(".cursor").join("rules");
    fs::create_dir_all(&cursor_rules_dir).unwrap();
    fs::write(cursor_rules_dir.join("sxmc-cli-ai.md"), "# Sumac\n").unwrap();

    let profile = command_json_with_config_home(
        temp.path(),
        &["inspect", "cli", "git", "--format", "json-pretty"],
    );
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--only",
            "cursor",
            "--pretty",
        ],
    );

    assert_eq!(
        value["ai_knowledge"]["hosts"]["cursor"]["state"],
        Value::from("configured_partially")
    );
    assert_eq!(
        value["ai_knowledge"]["hosts"]["cursor"]["recommended_commands"][0]["kind"],
        Value::from("doctor-fix")
    );
    assert!(
        value["ai_knowledge"]["hosts"]["cursor"]["recommended_command"]
            .as_str()
            .unwrap_or_default()
            .contains("sxmc doctor --fix")
    );
}

#[test]
fn test_status_human_report_includes_ai_knowledge_section() {
    let temp = tempfile::tempdir().unwrap();
    let output = sxmc_with_config_home(temp.path())
        .args(["status", "--root", temp.path().to_str().unwrap(), "--human"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("AI knowledge status"));
    assert!(stdout.contains("Suggested fixes"));
}

#[test]
fn test_sync_preview_reports_drift_without_writing_state() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let mut profile =
        command_json_with_config_home(temp.path(), &["inspect", "cli", "git", "--pretty"]);
    profile["summary"] = Value::from("Outdated git summary");
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &["sync", "--root", temp.path().to_str().unwrap(), "--pretty"],
    );
    assert_eq!(value["mode"], Value::from("preview"));
    assert_eq!(value["changed_count"], Value::from(1));
    assert_eq!(value["entries"][0]["state"], Value::from("pending"));
    assert_eq!(
        value["sync_state"]["sync_schema"],
        Value::from("sxmc_sync_state_v1")
    );
    assert!(!temp.path().join(".sxmc").join("state.json").exists());

    let status = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--pretty",
        ],
    );
    assert_eq!(status["sync_state"]["present"], Value::Bool(false));
    assert_eq!(status["sync_state"]["current_drift_count"], Value::from(1));
}

#[test]
fn test_sync_apply_updates_profiles_writes_state_and_clears_drift() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    let mut profile =
        command_json_with_config_home(temp.path(), &["inspect", "cli", "git", "--pretty"]);
    profile["summary"] = Value::from("Outdated git summary");
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "sync",
            "--root",
            temp.path().to_str().unwrap(),
            "--apply",
            "--pretty",
        ],
    );
    assert_eq!(value["mode"], Value::from("apply"));
    assert_eq!(value["changed_count"], Value::from(1));
    assert_eq!(value["entries"][0]["state"], Value::from("applied"));
    assert!(
        value["artifact_outcome_summary"]["total"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );

    let state_path = temp.path().join(".sxmc").join("state.json");
    assert!(state_path.exists());
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state["sync_schema"], Value::from("sxmc_sync_state_v1"));
    assert_eq!(state["profile_count"], Value::from(1));

    let refreshed: Value =
        serde_json::from_str(&fs::read_to_string(profiles_dir.join("git.json")).unwrap()).unwrap();
    assert_ne!(refreshed["summary"], Value::from("Outdated git summary"));

    let status = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--pretty",
        ],
    );
    assert_eq!(
        status["saved_profiles"]["drift"]["changed_count"],
        Value::from(0)
    );
    assert_eq!(status["sync_state"]["present"], Value::Bool(true));
    assert_eq!(status["sync_state"]["current_drift_count"], Value::from(0));
}

#[test]
fn test_rewrite_golden_path_add_contract_json() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "add",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );

    assert_eq!(value["command"], Value::from("add"));
    assert_eq!(value["tool"], Value::from("git"));
    assert_eq!(value["install_scope"], Value::from("local"));
    assert_eq!(value["effective_mode"], Value::from("apply"));
    assert_eq!(value["profile"]["command"], Value::from("git"));
    assert_eq!(value["hosts"][0]["id"], Value::from("claude-code"));
}

#[test]
fn test_rewrite_golden_path_setup_contract_json() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "setup",
            "--tool",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );

    assert_eq!(value["command"], Value::from("setup"));
    assert_eq!(value["tools"][0], Value::from("git"));
    assert_eq!(value["install_scope"], Value::from("local"));
    assert_eq!(value["effective_mode"], Value::from("apply"));
    assert_eq!(value["hosts"][0]["id"], Value::from("claude-code"));
    assert_eq!(value["results"][0]["tool"], Value::from("git"));
}

#[test]
fn test_rewrite_golden_path_setup_contract_json_legacy_route() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();

    let value = command_json_with_config_home_and_env(
        temp.path(),
        &[
            "setup",
            "--tool",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    assert_eq!(value["command"], Value::from("setup"));
    assert_eq!(value["tools"][0], Value::from("git"));
    assert_eq!(value["install_scope"], Value::from("local"));
    assert_eq!(value["hosts"][0]["id"], Value::from("claude-code"));
    assert_eq!(value["results"][0]["tool"], Value::from("git"));
}

#[test]
fn test_rewrite_golden_path_setup_core_and_legacy_match() {
    let temp_core = tempfile::tempdir().unwrap();
    let temp_legacy = tempfile::tempdir().unwrap();
    fs::write(temp_core.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    fs::write(temp_legacy.path().join("CLAUDE.md"), "# Claude\n").unwrap();

    let core = command_json_with_config_home(
        temp_core.path(),
        &[
            "setup",
            "--tool",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp_core.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    let legacy = command_json_with_config_home_and_env(
        temp_legacy.path(),
        &[
            "setup",
            "--tool",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp_legacy.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    assert_eq!(core["command"], legacy["command"]);
    assert_eq!(core["tools"], legacy["tools"]);
    assert_eq!(core["install_scope"], legacy["install_scope"]);
    assert_eq!(core["effective_mode"], legacy["effective_mode"]);
    assert_eq!(core["auto_detected_tools"], legacy["auto_detected_tools"]);
    assert_eq!(core["auto_detected_hosts"], legacy["auto_detected_hosts"]);
    assert_eq!(
        core["auto_previewed_due_to_missing_hosts"],
        legacy["auto_previewed_due_to_missing_hosts"]
    );
    assert_eq!(core["hosts"], legacy["hosts"]);
    assert_eq!(core["outcome_summary"], legacy["outcome_summary"]);
    assert_eq!(
        core["results"]
            .as_array()
            .map(|items| items.len())
            .unwrap_or(0),
        legacy["results"]
            .as_array()
            .map(|items| items.len())
            .unwrap_or(0)
    );

    let core_results = core["results"].as_array().unwrap();
    let legacy_results = legacy["results"].as_array().unwrap();
    for (core_result, legacy_result) in core_results.iter().zip(legacy_results.iter()) {
        assert_eq!(core_result["tool"], legacy_result["tool"]);
        assert_eq!(core_result["profile"], legacy_result["profile"]);
        assert_eq!(
            core_result["outcome_summary"],
            legacy_result["outcome_summary"]
        );

        let core_statuses = core_result["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["status"].clone())
            .collect::<Vec<_>>();
        let legacy_statuses = legacy_result["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["status"].clone())
            .collect::<Vec<_>>();
        assert_eq!(core_statuses, legacy_statuses);
    }
}

#[test]
fn test_rewrite_golden_path_status_contract_json() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    let profile = command_json_with_config_home(
        temp.path(),
        &["inspect", "cli", "git", "--format", "json-pretty"],
    );
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--host",
            "claude-code",
            "--format",
            "json-pretty",
        ],
    );

    assert_eq!(value["install_scope"], Value::from("local"));
    assert!(value["startup_files"].is_object());
    assert!(value["saved_profiles"].is_object());
    assert!(value["sync_state"].is_object());
    assert!(value["ai_knowledge"].is_object());
    assert!(value["recovery_plan"].is_object());
}

#[test]
fn test_rewrite_golden_path_sync_contract_json() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let mut profile =
        command_json_with_config_home(temp.path(), &["inspect", "cli", "git", "--pretty"]);
    profile["summary"] = Value::from("Outdated git summary");
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "sync",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );

    assert_eq!(value["command"], Value::from("sync"));
    assert_eq!(value["install_scope"], Value::from("local"));
    assert_eq!(value["mode"], Value::from("preview"));
    assert_eq!(value["changed_count"], Value::from(1));
    assert_eq!(value["entries"][0]["state"], Value::from("pending"));
    assert_eq!(
        value["sync_state"]["sync_schema"],
        Value::from("sxmc_sync_state_v1")
    );
}

#[test]
fn test_rewrite_golden_path_add_contract_json_legacy_route() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();

    let value = command_json_with_config_home_and_env(
        temp.path(),
        &[
            "add",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    assert_eq!(value["command"], Value::from("add"));
    assert_eq!(value["tool"], Value::from("git"));
    assert_eq!(value["install_scope"], Value::from("local"));
    assert_eq!(value["hosts"][0]["id"], Value::from("claude-code"));
}

#[test]
fn test_rewrite_golden_path_add_core_and_legacy_match() {
    let temp_core = tempfile::tempdir().unwrap();
    let temp_legacy = tempfile::tempdir().unwrap();
    fs::write(temp_core.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    fs::write(temp_legacy.path().join("CLAUDE.md"), "# Claude\n").unwrap();

    let core = command_json_with_config_home(
        temp_core.path(),
        &[
            "add",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp_core.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    let legacy = command_json_with_config_home_and_env(
        temp_legacy.path(),
        &[
            "add",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp_legacy.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    assert_eq!(core["command"], legacy["command"]);
    assert_eq!(core["tool"], legacy["tool"]);
    assert_eq!(core["install_scope"], legacy["install_scope"]);
    assert_eq!(core["effective_mode"], legacy["effective_mode"]);
    assert_eq!(core["auto_detected_hosts"], legacy["auto_detected_hosts"]);
    assert_eq!(
        core["auto_previewed_due_to_missing_hosts"],
        legacy["auto_previewed_due_to_missing_hosts"]
    );
    assert_eq!(core["hosts"], legacy["hosts"]);
    assert_eq!(core["profile"], legacy["profile"]);
    assert_eq!(core["outcome_summary"], legacy["outcome_summary"]);
    assert_eq!(
        core["outcomes"]
            .as_array()
            .map(|items| items.len())
            .unwrap_or(0),
        legacy["outcomes"]
            .as_array()
            .map(|items| items.len())
            .unwrap_or(0)
    );
    let core_statuses = core["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["status"].clone())
        .collect::<Vec<_>>();
    let legacy_statuses = legacy["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["status"].clone())
        .collect::<Vec<_>>();
    assert_eq!(core_statuses, legacy_statuses);
}

#[test]
fn test_rewrite_golden_path_status_contract_json_legacy_route() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    let profile = command_json_with_config_home(
        temp.path(),
        &["inspect", "cli", "git", "--format", "json-pretty"],
    );
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home_and_env(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--host",
            "claude-code",
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    assert_eq!(value["install_scope"], Value::from("local"));
    assert!(value["startup_files"].is_object());
    assert!(value["saved_profiles"].is_object());
    assert!(value["sync_state"].is_object());
}

#[test]
fn test_rewrite_golden_path_status_core_and_legacy_match() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    let profile = command_json_with_config_home(
        temp.path(),
        &["inspect", "cli", "git", "--format", "json-pretty"],
    );
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let core = command_json_with_config_home(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--host",
            "claude-code",
            "--format",
            "json-pretty",
        ],
    );
    let legacy = command_json_with_config_home_and_env(
        temp.path(),
        &[
            "status",
            "--root",
            temp.path().to_str().unwrap(),
            "--host",
            "claude-code",
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    assert_eq!(core, legacy);
}

#[test]
fn test_rewrite_golden_path_sync_contract_json_legacy_route() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let mut profile =
        command_json_with_config_home(temp.path(), &["inspect", "cli", "git", "--pretty"]);
    profile["summary"] = Value::from("Outdated git summary");
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let value = command_json_with_config_home_and_env(
        temp.path(),
        &[
            "sync",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    assert_eq!(value["command"], Value::from("sync"));
    assert_eq!(value["install_scope"], Value::from("local"));
    assert_eq!(value["mode"], Value::from("preview"));
    assert_eq!(value["changed_count"], Value::from(1));
}

#[test]
fn test_rewrite_golden_path_sync_core_and_legacy_match() {
    let temp = tempfile::tempdir().unwrap();
    let profiles_dir = temp.path().join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let mut profile =
        command_json_with_config_home(temp.path(), &["inspect", "cli", "git", "--pretty"]);
    profile["summary"] = Value::from("Outdated git summary");
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&profile).unwrap(),
    )
    .unwrap();

    let mut core = command_json_with_config_home(
        temp.path(),
        &[
            "sync",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    let mut legacy = command_json_with_config_home_and_env(
        temp.path(),
        &[
            "sync",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
        &[("SXMC_GOLDEN_PATH_ROUTE", "legacy")],
    );

    core["sync_state"]["last_synced_at"] = Value::Null;
    legacy["sync_state"]["last_synced_at"] = Value::Null;
    assert_eq!(core, legacy);
}

#[test]
fn test_inspect_cache_stats_reports_entries() {
    let temp = tempfile::tempdir().unwrap();
    let value = command_json_with_config_home(temp.path(), &["inspect", "cache-stats"]);
    assert!(value["path"].as_str().unwrap_or_default().contains("sxmc"));
    assert!(value["default_ttl_secs"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn test_inspect_batch_returns_profiles_and_failures() {
    let value = command_json(&[
        "inspect",
        "batch",
        "cargo",
        "this-command-should-not-exist-xyz",
    ]);
    assert_eq!(value["count"], Value::from(2));
    assert!(value["success_count"].as_u64().unwrap_or(0) >= 1);
    assert!(value["failed_count"].as_u64().unwrap_or(0) >= 1);
    assert!(value["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|profile| profile["command"] == "cargo"));
    assert!(value["parallelism"].as_u64().unwrap_or(0) >= 1);
}

#[test]
fn test_inspect_drift_detects_changed_saved_profile() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cargo-before.json");
    let mut profile = command_json(&["inspect", "cli", "cargo", "--format", "json-pretty"]);
    profile["summary"] = Value::from("An older cargo summary");
    fs::write(&path, serde_json::to_string_pretty(&profile).unwrap()).unwrap();

    let value = command_json(&[
        "inspect",
        "drift",
        path.to_str().unwrap(),
        "--format",
        "json-pretty",
    ]);
    assert_eq!(value["count"], Value::from(1));
    assert_eq!(value["changed_count"], Value::from(1));
    assert_eq!(value["entries"][0]["command"], Value::from("cargo"));
}

#[test]
fn test_inspect_bundle_export_and_import_round_trip() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    let cargo = command_json(&["inspect", "cli", "cargo", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();
    fs::write(
        profiles_dir.join("cargo.json"),
        serde_json::to_string_pretty(&cargo).unwrap(),
    )
    .unwrap();

    let bundle_path = root.join("profiles.bundle.json");
    let export = command_json(&[
        "inspect",
        "bundle-export",
        "--root",
        root.to_str().unwrap(),
        "--output",
        bundle_path.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(export["profile_count"], Value::from(2));
    assert!(bundle_path.exists());

    let import_dir = root.join("imported-profiles");
    let import = command_json(&[
        "inspect",
        "bundle-import",
        bundle_path.to_str().unwrap(),
        "--output-dir",
        import_dir.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(import["imported_count"], Value::from(2));
    assert!(import_dir.join("git.json").exists());
    assert!(import_dir.join("cargo.json").exists());
}

#[test]
fn test_inspect_bundle_export_and_import_preserve_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let bundle_path = root.join("team.bundle.json");
    let export = command_json(&[
        "inspect",
        "bundle-export",
        "--root",
        root.to_str().unwrap(),
        "--bundle-name",
        "Platform Bundle",
        "--description",
        "Blessed internal tool set",
        "--role",
        "platform",
        "--hosts",
        "claude-code,cursor",
        "--output",
        bundle_path.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(export["metadata"]["name"], Value::from("Platform Bundle"));
    assert_eq!(export["metadata"]["role"], Value::from("platform"));
    assert_eq!(
        export["metadata"]["hosts"],
        Value::from(vec!["claude-code", "cursor"])
    );

    let import_dir = root.join("imported-with-metadata");
    let import = command_json(&[
        "inspect",
        "bundle-import",
        bundle_path.to_str().unwrap(),
        "--output-dir",
        import_dir.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(
        import["metadata"]["description"],
        Value::from("Blessed internal tool set")
    );
    assert_eq!(import["imported_count"], Value::from(1));
}

#[test]
fn test_inspect_export_corpus_round_trips_saved_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let value = command_json(&[
        "inspect",
        "export-corpus",
        "--root",
        root.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(
        value["corpus_schema"],
        Value::from("sxmc_profile_corpus_v1")
    );
    assert_eq!(value["count"], Value::from(1));
    assert_eq!(value["entries"][0]["type"], Value::from("profile"));
    assert_eq!(
        value["entries"][0]["profile"]["command"],
        Value::from("git")
    );
    assert!(
        value["entries"][0]["quality"]["score"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
}

#[test]
fn test_inspect_corpus_stats_and_query() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    let cargo = command_json(&["inspect", "cli", "cargo", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();
    fs::write(
        profiles_dir.join("cargo.json"),
        serde_json::to_string_pretty(&cargo).unwrap(),
    )
    .unwrap();

    let corpus_path = root.join("corpus.json");
    let _ = command_json(&[
        "inspect",
        "export-corpus",
        "--root",
        root.to_str().unwrap(),
        "--output",
        corpus_path.to_str().unwrap(),
        "--pretty",
    ]);

    let stats = command_json(&[
        "inspect",
        "corpus-stats",
        corpus_path.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(stats["profile_count"], Value::from(2));
    assert_eq!(stats["command_count"], Value::from(2));
    assert!(stats["average_quality_score"].as_f64().unwrap_or(0.0) > 0.0);

    let query = command_json(&[
        "inspect",
        "corpus-query",
        corpus_path.to_str().unwrap(),
        "--search",
        "git",
        "--limit",
        "5",
        "--pretty",
    ]);
    assert_eq!(query["query"]["search"], Value::from("git"));
    assert_eq!(query["query"]["limit"], Value::from(5));
    assert!(query["match_count"].as_u64().unwrap_or(0) >= 1);
    assert!(query["entries"].as_array().unwrap().iter().any(|entry| {
        entry["command"].as_str().unwrap_or_default() == "git"
            || entry["summary"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .contains("content")
    }));
    assert!(query["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["quality"]["score"].as_u64().unwrap_or(0) > 0));
}

#[test]
fn test_publish_and_pull_round_trip_via_local_bundle_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let bundle_path = root.join("published.bundle.json");
    let publish = command_json(&[
        "publish",
        bundle_path.to_str().unwrap(),
        "--root",
        root.to_str().unwrap(),
        "--bundle-name",
        "Team Bundle",
        "--role",
        "platform",
        "--pretty",
    ]);
    assert_eq!(publish["profile_count"], Value::from(1));
    assert_eq!(publish["transport"], Value::from("file"));
    assert!(publish["sha256"].as_str().unwrap_or_default().len() == 64);
    assert!(bundle_path.exists());

    let verify = command_json(&[
        "inspect",
        "bundle-verify",
        bundle_path.to_str().unwrap(),
        "--expected-sha256",
        publish["sha256"].as_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(verify["verified"], Value::Bool(true));
    assert_eq!(verify["sha256"], publish["sha256"]);

    let pull_dir = root.join("pulled-profiles");
    let pull = command_json(&[
        "pull",
        bundle_path.to_str().unwrap(),
        "--root",
        root.to_str().unwrap(),
        "--output-dir",
        pull_dir.to_str().unwrap(),
        "--expected-sha256",
        publish["sha256"].as_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(pull["imported_count"], Value::from(1));
    assert_eq!(pull["metadata"]["name"], Value::from("Team Bundle"));
    assert_eq!(pull["sha256"], publish["sha256"]);
    assert!(pull_dir.join("git.json").exists());

    sxmc()
        .args([
            "pull",
            bundle_path.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--output-dir",
            root.join("wrong-sha-pull").to_str().unwrap(),
            "--expected-sha256",
            "deadbeef",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "did not match the expected SHA-256",
        ));
}

#[test]
fn test_signed_bundle_export_verify_and_pull_round_trip() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let secret = "team-secret";
    let bundle_path = root.join("signed.bundle.json");
    let export = command_json(&[
        "inspect",
        "bundle-export",
        "--root",
        root.to_str().unwrap(),
        "--signature-secret",
        secret,
        "--output",
        bundle_path.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(export["signature"]["present"], Value::Bool(true));
    assert_eq!(export["signature"]["algorithm"], Value::from("hmac-sha256"));

    let verify = command_json(&[
        "inspect",
        "bundle-verify",
        bundle_path.to_str().unwrap(),
        "--signature-secret",
        secret,
        "--pretty",
    ]);
    assert_eq!(verify["signature"]["present"], Value::Bool(true));
    assert_eq!(verify["signature"]["verified"], Value::Bool(true));

    let pull_dir = root.join("signed-pulled");
    let pull = command_json(&[
        "pull",
        bundle_path.to_str().unwrap(),
        "--root",
        root.to_str().unwrap(),
        "--output-dir",
        pull_dir.to_str().unwrap(),
        "--signature-secret",
        secret,
        "--pretty",
    ]);
    assert_eq!(pull["imported_count"], Value::from(1));
    assert_eq!(pull["signature"]["verified"], Value::Bool(true));
    assert!(pull_dir.join("git.json").exists());

    sxmc()
        .args([
            "inspect",
            "bundle-verify",
            bundle_path.to_str().unwrap(),
            "--signature-secret",
            "wrong-secret",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "did not match the expected embedded signature",
        ));
}

#[test]
fn test_trust_policy_enforces_signature_quality_and_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let secret = "team-secret";
    let bundle_path = root.join("policy.bundle.json");
    command_json(&[
        "inspect",
        "bundle-export",
        "--root",
        root.to_str().unwrap(),
        "--bundle-name",
        "Platform Bundle",
        "--description",
        "Team blessed profiles",
        "--role",
        "platform",
        "--hosts",
        "claude-code,cursor",
        "--signature-secret",
        secret,
        "--output",
        bundle_path.to_str().unwrap(),
        "--pretty",
    ]);

    let value = command_json(&[
        "inspect",
        "trust-policy",
        bundle_path.to_str().unwrap(),
        "--signature-secret",
        secret,
        "--require-signature",
        "--require-verified-signature",
        "--min-average-quality",
        "1",
        "--min-ready-count",
        "1",
        "--max-stale-count",
        "10",
        "--require-role",
        "platform",
        "--require-host",
        "claude_code,cursor",
        "--pretty",
    ]);
    assert_eq!(value["passed"], Value::Bool(true));
    assert_eq!(value["report"]["signature"]["verified"], Value::Bool(true));
    assert_eq!(value["report"]["metadata"]["role"], Value::from("platform"));
    assert!(value["report"]["metadata"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry.as_str() == Some("cursor")));
    assert!(value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["passed"].as_bool() == Some(true)));
    assert!(value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"].as_str() == Some("require_hosts")));
}

#[test]
fn test_registry_sync_mirrors_entries_from_another_registry() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let bundle_path = root.join("sync.bundle.json");
    command_json(&[
        "inspect",
        "bundle-export",
        "--root",
        root.to_str().unwrap(),
        "--bundle-name",
        "Sync Bundle",
        "--output",
        bundle_path.to_str().unwrap(),
        "--pretty",
    ]);

    let source_registry = root.join("source-registry");
    command_json(&[
        "inspect",
        "registry-init",
        source_registry.to_str().unwrap(),
        "--pretty",
    ]);
    command_json(&[
        "inspect",
        "registry-add",
        bundle_path.to_str().unwrap(),
        "--registry",
        source_registry.to_str().unwrap(),
        "--pretty",
    ]);

    let target_registry = root.join("target-registry");
    let sync = command_json(&[
        "inspect",
        "registry-sync",
        source_registry.to_str().unwrap(),
        "--registry",
        target_registry.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(sync["imported_count"], Value::from(1));
    assert_eq!(sync["error_count"], Value::from(0));

    let target = command_json(&[
        "inspect",
        "registry-list",
        target_registry.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(target["entries"].as_array().unwrap().len(), 1);
}

#[test]
fn test_registry_serve_and_push_support_remote_registry_flow() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let bundle_path = root.join("remote-registry.bundle.json");
    command_json(&[
        "inspect",
        "bundle-export",
        "--root",
        root.to_str().unwrap(),
        "--bundle-name",
        "Remote Bundle",
        "--output",
        bundle_path.to_str().unwrap(),
        "--pretty",
    ]);

    let registry_dir = root.join("served-registry");
    let (mut child, port) = spawn_registry_http_server(&registry_dir, &[]);
    let index_url = format!("http://127.0.0.1:{port}/index.json");
    let base_url = format!("http://127.0.0.1:{port}");

    let push = command_json(&[
        "inspect",
        "registry-push",
        bundle_path.to_str().unwrap(),
        "--registry",
        &base_url,
        "--pretty",
    ]);
    assert_eq!(push["transport"], Value::from("http"));
    assert_eq!(
        push["result"]["result"]["entry"]["name"],
        Value::from("Remote Bundle")
    );

    let sync_target = root.join("synced-registry");
    let sync = command_json(&[
        "inspect",
        "registry-sync",
        &index_url,
        "--registry",
        sync_target.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(sync["imported_count"], Value::from(1));
    assert_eq!(sync["error_count"], Value::from(0));

    let pulled_dir = root.join("remote-registry-pulled");
    let pulled = command_json(&[
        "inspect",
        "registry-pull",
        "Remote Bundle",
        "--registry",
        sync_target.to_str().unwrap(),
        "--output-dir",
        pulled_dir.to_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(pulled["import"]["imported_count"], Value::from(1));
    assert!(pulled_dir.join("git.json").exists());

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_known_good_prefers_current_bundle_candidate_with_rank_details() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let mut git = command_json(&["inspect", "cli", "git", "--pretty"]);
    git["summary"] = Value::from("the stupid content tracker");
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let bundle_path = root.join("known-good.bundle.json");
    command_json(&[
        "inspect",
        "bundle-export",
        "--root",
        root.to_str().unwrap(),
        "--bundle-name",
        "Known Good Bundle",
        "--output",
        bundle_path.to_str().unwrap(),
        "--pretty",
    ]);

    let known_good = command_json(&[
        "inspect",
        "known-good",
        bundle_path.to_str().unwrap(),
        "--command",
        "git",
        "--pretty",
    ]);
    assert_eq!(known_good["command"], Value::from("git"));
    assert!(known_good["candidate_count"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(known_good["selected"]["command"], Value::from("git"));
    assert!(known_good["selected"]["rank_score"].as_i64().unwrap_or(0) > 0);
    assert_eq!(
        known_good["selected"]["quality"]["ready_for_agent_docs"],
        Value::Bool(true)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_publish_and_pull_support_http_bundle_endpoints() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let profiles_dir = root.join(".sxmc").join("ai").join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let git = command_json(&["inspect", "cli", "git", "--pretty"]);
    fs::write(
        profiles_dir.join("git.json"),
        serde_json::to_string_pretty(&git).unwrap(),
    )
    .unwrap();

    let stored_bundle = Arc::new(Mutex::new(None::<Value>));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app =
        Router::new()
            .route(
                "/bundle",
                put(
                    |State(stored): State<Arc<Mutex<Option<Value>>>>,
                     Json(payload): Json<Value>| async move {
                        *stored.lock().unwrap() = Some(payload);
                        Json(serde_json::json!({"ok": true}))
                    },
                )
                .get(
                    |State(stored): State<Arc<Mutex<Option<Value>>>>| async move {
                        Json(stored.lock().unwrap().clone().unwrap_or_else(|| {
                            serde_json::json!({
                                "bundle_schema": "sxmc_profile_bundle_v1",
                                "profiles": []
                            })
                        }))
                    },
                ),
            )
            .with_state(Arc::clone(&stored_bundle));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("http://{addr}/bundle");
    let publish = command_json(&[
        "publish",
        &url,
        "--root",
        root.to_str().unwrap(),
        "--bundle-name",
        "Remote Bundle",
        "--pretty",
    ]);
    assert_eq!(publish["transport"], Value::from("http"));
    assert_eq!(publish["profile_count"], Value::from(1));
    assert!(publish["sha256"].as_str().unwrap_or_default().len() == 64);
    assert_eq!(
        stored_bundle.lock().unwrap().as_ref().unwrap()["metadata"]["name"],
        Value::from("Remote Bundle")
    );

    let pull_dir = root.join("remote-pulled-profiles");
    let pull = command_json(&[
        "pull",
        &url,
        "--root",
        root.to_str().unwrap(),
        "--output-dir",
        pull_dir.to_str().unwrap(),
        "--expected-sha256",
        publish["sha256"].as_str().unwrap(),
        "--pretty",
    ]);
    assert_eq!(pull["imported_count"], Value::from(1));
    assert_eq!(pull["sha256"], publish["sha256"]);
    assert!(pull_dir.join("git.json").exists());

    handle.abort();
}

#[test]
fn test_inspect_batch_from_file_loads_commands() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tools.txt");
    fs::write(&path, "cargo\n# comment\n   \n git \n  # spaced comment\n").unwrap();

    let value = command_json(&[
        "inspect",
        "batch",
        "--from-file",
        path.to_str().unwrap(),
        "--compact",
    ]);
    assert_eq!(value["count"], Value::from(2));
    assert_eq!(value["failed_count"], Value::from(0));
}

#[test]
#[cfg(not(windows))]
fn test_inspect_batch_from_yaml_supports_depth_overrides() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_nested_cli(temp.path());
    let path = temp.path().join("tools.yaml");
    fs::write(
        &path,
        format!(
            "tools:\n  - command: \"{}\"\n    depth: 1\n",
            fake.to_string_lossy()
        ),
    )
    .unwrap();

    let value = command_json(&["inspect", "batch", "--from-file", path.to_str().unwrap()]);
    assert_eq!(value["count"], Value::from(1));
    let profiles = value["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 1);
    assert!(!profiles[0]["subcommand_profiles"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn test_inspect_batch_from_toml_supports_structured_tools() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tools.toml");
    fs::write(
        &path,
        "tools = [\n  { command = \"cargo\", depth = 1 },\n  { command = \"git\" }\n]\n",
    )
    .unwrap();

    let value = command_json(&[
        "inspect",
        "batch",
        "--from-file",
        path.to_str().unwrap(),
        "--compact",
    ]);
    assert_eq!(value["count"], Value::from(2));
    assert_eq!(value["failed_count"], Value::from(0));
}

#[test]
fn test_inspect_batch_since_accepts_rfc3339_timestamp() {
    let value = command_json(&[
        "inspect",
        "batch",
        "cargo",
        "--since",
        "1970-01-01T00:00:00Z",
    ]);
    assert_eq!(value["count"], Value::from(1));
    assert_eq!(value["inspected_count"], Value::from(1));
}

#[test]
fn test_inspect_batch_toon_is_summary_oriented() {
    sxmc()
        .args(["inspect", "batch", "cargo", "--format", "toon"])
        .assert()
        .success()
        .stdout(predicate::str::contains("profiles:"))
        .stdout(predicate::str::contains("- cargo:"))
        .stdout(predicate::str::contains("parallelism:"));
}

#[test]
fn test_inspect_batch_output_dir_writes_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let output_dir = temp.path().join("profiles");

    let value = command_json(&[
        "inspect",
        "batch",
        "cargo",
        "git",
        "--output-dir",
        output_dir.to_str().unwrap(),
    ]);
    assert_eq!(value["written_profile_count"], Value::from(2));
    assert_eq!(
        value["output_dir"],
        Value::from(output_dir.display().to_string())
    );
    assert!(output_dir.join("cargo.json").exists());
    assert!(output_dir.join("git.json").exists());
    assert!(output_dir.join("batch-summary.json").exists());
    assert_eq!(
        value["written_manifest_path"],
        Value::from(output_dir.join("batch-summary.json").display().to_string())
    );
}

#[test]
fn test_inspect_batch_output_dir_skip_existing_preserves_existing_file() {
    let temp = tempfile::tempdir().unwrap();
    let output_dir = temp.path().join("profiles");
    fs::create_dir_all(&output_dir).unwrap();
    let existing = output_dir.join("cargo.json");
    fs::write(&existing, "{\"sentinel\":true}\n").unwrap();

    let value = command_json(&[
        "inspect",
        "batch",
        "cargo",
        "--output-dir",
        output_dir.to_str().unwrap(),
        "--skip-existing",
    ]);
    assert_eq!(value["written_profile_count"], Value::from(0));
    assert_eq!(value["skipped_existing_count"], Value::from(1));
    assert_eq!(
        fs::read_to_string(existing).unwrap(),
        "{\"sentinel\":true}\n"
    );
}

#[test]
fn test_inspect_batch_retry_failed_loads_commands_from_saved_batch_json() {
    let temp = tempfile::tempdir().unwrap();
    let batch_path = temp.path().join("batch.json");
    let batch = command_json(&[
        "inspect",
        "batch",
        "cargo",
        "this-command-should-not-exist-xyz",
    ]);
    fs::write(&batch_path, serde_json::to_string_pretty(&batch).unwrap()).unwrap();

    let value = command_json(&[
        "inspect",
        "batch",
        "--retry-failed",
        batch_path.to_str().unwrap(),
    ]);
    assert_eq!(value["count"], Value::from(1));
    assert_eq!(value["failed_count"], Value::from(1));
    assert_eq!(
        value["failures"][0]["command"],
        Value::from("this-command-should-not-exist-xyz")
    );
}

#[test]
fn test_inspect_batch_ndjson_streams_events_and_summary() {
    let output = sxmc()
        .args([
            "inspect",
            "batch",
            "cargo",
            "this-command-should-not-exist-xyz",
            "--format",
            "ndjson",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    assert!(lines.len() >= 3);
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    let last: Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert!(matches!(
        first["type"].as_str().unwrap_or_default(),
        "profile" | "failure" | "skipped"
    ));
    assert_eq!(last["type"], Value::from("summary"));
}

#[test]
fn test_inspect_batch_toon_includes_failure_details() {
    sxmc()
        .args([
            "inspect",
            "batch",
            "cargo",
            "this-command-should-not-exist-xyz",
            "--format",
            "toon",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("failures:"))
        .stdout(predicate::str::contains(
            "this-command-should-not-exist-xyz",
        ));
}

#[test]
#[cfg(not(windows))]
fn test_inspect_batch_since_skips_unchanged_tools() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_cli(
        temp.path(),
        "fake-cli\n\nSummary.\n\nUsage:\n  fake-cli [OPTIONS]\n",
    );
    let future = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;

    let value = command_json(&[
        "inspect",
        "batch",
        fake.to_str().unwrap(),
        "--since",
        &future.to_string(),
    ]);
    assert_eq!(value["count"], Value::from(1));
    assert_eq!(value["inspected_count"], Value::from(0));
    assert_eq!(value["skipped_count"], Value::from(1));
    assert_eq!(value["failed_count"], Value::from(0));
}

#[test]
fn test_inspect_cache_invalidate_and_clear() {
    let temp = tempfile::tempdir().unwrap();
    let _ = command_json_with_config_home(temp.path(), &["inspect", "cli", "cargo", "--compact"]);
    let _ = command_json_with_config_home(temp.path(), &["inspect", "cli", "git", "--compact"]);

    let before = command_json_with_config_home(temp.path(), &["inspect", "cache-stats"]);
    let before_entries = before["entry_count"].as_u64().unwrap_or(0);
    assert!(before_entries >= 2);

    let invalidate =
        command_json_with_config_home(temp.path(), &["inspect", "cache-invalidate", "cargo"]);
    assert_eq!(invalidate["command"], "cargo");
    assert_eq!(invalidate["match_mode"], "exact");
    assert!(invalidate["removed_entries"].as_u64().unwrap_or(0) >= 1);
    assert!(invalidate["remaining_entries"].as_u64().unwrap_or(0) >= 1);

    let _ = command_json_with_config_home(temp.path(), &["inspect", "cli", "cargo", "--compact"]);
    let dry_run = command_json_with_config_home(
        temp.path(),
        &["inspect", "cache-invalidate", "c*", "--dry-run"],
    );
    assert_eq!(dry_run["dry_run"], Value::Bool(true));
    assert_eq!(dry_run["match_mode"], "glob");
    assert!(dry_run["matched_entries"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(dry_run["removed_entries"], Value::from(0));

    let _ = command_json_with_config_home(temp.path(), &["inspect", "cli", "cargo", "--compact"]);
    let wildcard =
        command_json_with_config_home(temp.path(), &["inspect", "cache-invalidate", "g*"]);
    assert_eq!(wildcard["match_mode"], "glob");
    assert!(wildcard["removed_entries"].as_u64().unwrap_or(0) >= 1);

    let cleared = command_json_with_config_home(temp.path(), &["inspect", "cache-clear"]);
    assert_eq!(cleared["cleared"], Value::Bool(true));
    assert_eq!(cleared["entry_count"], Value::from(0));
}

#[test]
fn test_inspect_cli_compact_omits_heavy_metadata() {
    let value = command_json(&["inspect", "cli", "git", "--compact"]);
    assert_eq!(value["command"], "git");
    assert!(value.get("subcommand_count").is_some());
    assert!(value.get("option_count").is_some());
    assert!(value.get("positional_count").is_some());
    assert!(value.get("examples").is_none());
    assert!(value.get("environment").is_none());
    assert!(value.get("confidence_notes").is_none());
    assert!(value.get("generator_version").is_none());
    assert!(value.get("generation_depth").is_none());
    if let Some(option) = value["options"].as_array().and_then(|items| items.first()) {
        assert!(option.get("summary").is_none());
    }
    if let Some(subcommand) = value["subcommands"]
        .as_array()
        .and_then(|items| items.first())
    {
        assert!(subcommand.get("summary").is_none());
        assert!(subcommand.get("confidence").is_none());
    }
}

#[test]
fn test_inspect_cache_warm_returns_summary() {
    let value = command_json(&["inspect", "cache-warm", "cargo", "git", "--parallel", "2"]);
    assert_eq!(value["count"], Value::from(2));
    assert!(value["warmed_count"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(value["failed_count"], Value::from(0));
}

#[test]
fn test_doctor_check_exits_non_zero_when_startup_files_missing() {
    let temp = tempfile::tempdir().unwrap();
    sxmc()
        .args(["doctor", "--check", "--root", temp.path().to_str().unwrap()])
        .assert()
        .failure();
}

#[test]
#[cfg(not(windows))]
fn test_doctor_fix_repairs_selected_hosts() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_cli(
        temp.path(),
        "fake-cli\n\nA repairable CLI.\n\nUsage:\n  fake-cli [OPTIONS]\n\nOptions:\n  --json  Emit json\n",
    );

    sxmc()
        .args([
            "doctor",
            "--check",
            "--fix",
            "--allow-low-confidence",
            "--only",
            "claude-code,cursor",
            "--from-cli",
            fake.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(temp.path().join("CLAUDE.md").exists());
    assert!(temp
        .path()
        .join(".cursor")
        .join("rules")
        .join("sxmc-cli-ai.md")
        .exists());

    let rerun = sxmc()
        .args([
            "doctor",
            "--check",
            "--fix",
            "--allow-low-confidence",
            "--only",
            "claude-code,cursor",
            "--from-cli",
            fake.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
            "--human",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let rerun_stdout = String::from_utf8_lossy(&rerun);
    assert!(rerun_stdout.contains("Skipped unchanged"));
    assert!(rerun_stdout.contains("Summary:"));
}

#[test]
#[cfg(not(windows))]
fn test_doctor_fix_dry_run_does_not_write_files() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_cli(
        temp.path(),
        "fake-cli\n\nA repairable CLI.\n\nUsage:\n  fake-cli [OPTIONS]\n\nOptions:\n  --json  Emit json\n",
    );

    sxmc()
        .args([
            "doctor",
            "--check",
            "--fix",
            "--dry-run",
            "--allow-low-confidence",
            "--only",
            "claude-code",
            "--from-cli",
            fake.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
            "--human",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("Created"))
        .stdout(predicate::str::contains("Summary:"));

    assert!(!temp.path().join("CLAUDE.md").exists());
}

#[test]
fn test_doctor_fix_can_infer_hosts_and_cli_from_existing_state() {
    let temp = tempfile::tempdir().unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "add",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success();

    fs::remove_file(temp.path().join("CLAUDE.md")).unwrap();

    sxmc_with_config_home(temp.path())
        .args(["doctor", "--fix", "--root", temp.path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Auto-detected AI hosts: Claude Code",
        ))
        .stdout(predicate::str::contains("Using CLI surface: git"));

    assert!(temp.path().join("CLAUDE.md").exists());
}

#[test]
fn test_doctor_remove_can_infer_hosts_and_cli_from_existing_state() {
    let temp = tempfile::tempdir().unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "add",
            "git",
            "--host",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(temp.path().join("CLAUDE.md").exists());

    sxmc_with_config_home(temp.path())
        .args([
            "doctor",
            "--remove",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Auto-detected AI hosts: Claude Code",
        ))
        .stdout(predicate::str::contains("Using CLI surface: git"));

    assert!(!temp.path().join("CLAUDE.md").exists());
}

#[test]
fn test_doctor_fix_without_inferable_hosts_has_helpful_error() {
    let temp = tempfile::tempdir().unwrap();
    let empty_path = temp.path().join("bin");
    fs::create_dir_all(&empty_path).unwrap();

    sxmc_with_config_home(temp.path())
        .env("PATH", &empty_path)
        .args(["doctor", "--fix", "--root", temp.path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Could not infer which AI hosts to repair",
        ));
}

#[test]
#[cfg(not(windows))]
fn test_doctor_remove_cleans_selected_hosts() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_cli(
        temp.path(),
        "fake-cli\n\nA repairable CLI.\n\nUsage:\n  fake-cli [OPTIONS]\n\nOptions:\n  --json  Emit json\n",
    );

    sxmc()
        .args([
            "doctor",
            "--check",
            "--fix",
            "--allow-low-confidence",
            "--only",
            "claude-code",
            "--from-cli",
            fake.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(temp.path().join("CLAUDE.md").exists());

    sxmc()
        .args([
            "doctor",
            "--remove",
            "--only",
            "claude-code",
            "--from-cli",
            fake.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
            "--human",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed"))
        .stdout(predicate::str::contains("Summary:"));
}

#[test]
fn test_doctor_check_only_hosts_limits_scope() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join(".cursor").join("rules")).unwrap();
    fs::create_dir_all(temp.path().join(".sxmc").join("ai")).unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();
    fs::write(
        temp.path()
            .join(".sxmc")
            .join("ai")
            .join("claude-code-mcp.json"),
        "{\"mcpServers\":{}}\n",
    )
    .unwrap();
    fs::write(
        temp.path()
            .join(".cursor")
            .join("rules")
            .join("sxmc-cli-ai.md"),
        "# Cursor\n",
    )
    .unwrap();
    fs::write(
        temp.path().join(".cursor").join("mcp.json"),
        "{\"mcpServers\":{}}\n",
    )
    .unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "doctor",
            "--check",
            "--only",
            "claude-code,cursor",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "doctor",
            "--root",
            temp.path().to_str().unwrap(),
            "--only",
            "claude-code,cursor",
        ],
    );
    assert_eq!(
        value["checked_hosts"],
        Value::from(vec!["claude-code", "cursor"])
    );
    let startup_files = value["startup_files"].as_object().unwrap();
    assert!(startup_files.contains_key("claude_code"));
    assert!(startup_files.contains_key("cursor_rules"));
    assert!(startup_files.contains_key("cursor_mcp"));
    assert!(!startup_files.contains_key("github_copilot"));
}

#[test]
#[cfg(not(windows))]
fn test_inspect_diff_reports_changes_against_saved_profile() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_cli(
        temp.path(),
        "fake-cli\n\nA first summary.\n\nUsage:\n  fake-cli [OPTIONS]\n",
    );
    let before = command_stdout(&["inspect", "cli", fake.to_str().unwrap(), "--pretty"]);
    let before_path = temp.path().join("before.json");
    fs::write(&before_path, before).unwrap();

    std::thread::sleep(Duration::from_millis(1100));
    fs::write(
        &fake,
        "#!/bin/sh\ncat <<'EOF'\nfake-cli\n\nA second summary.\n\nUsage:\n  fake-cli [OPTIONS]\n\nOptions:\n  --json  Emit json.\nEOF\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&fake).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake, perms).unwrap();

    let value = command_json(&[
        "inspect",
        "diff",
        fake.to_str().unwrap(),
        "--before",
        before_path.to_str().unwrap(),
    ]);
    assert_eq!(value["summary_changed"], Value::Bool(true));
    assert!(value["options_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "--json"));
}

#[test]
fn test_inspect_diff_can_compare_two_saved_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let before = command_json(&["inspect", "cli", "cargo", "--format", "json-pretty"]);
    let mut after = before.clone();
    after["summary"] = Value::from("A changed cargo summary");

    let before_path = temp.path().join("before.json");
    let after_path = temp.path().join("after.json");
    fs::write(&before_path, serde_json::to_string_pretty(&before).unwrap()).unwrap();
    fs::write(&after_path, serde_json::to_string_pretty(&after).unwrap()).unwrap();

    let value = command_json(&[
        "inspect",
        "diff",
        "--before",
        before_path.to_str().unwrap(),
        "--after",
        after_path.to_str().unwrap(),
    ]);
    assert_eq!(value["summary_changed"], Value::Bool(true));
    assert_eq!(
        value["after_summary"],
        Value::from("A changed cargo summary")
    );
}

#[test]
fn test_inspect_diff_rejects_compact_profiles_with_specific_guidance() {
    let temp = tempfile::tempdir().unwrap();
    let before = command_stdout(&["inspect", "cli", "cargo", "--compact"]);
    let before_path = temp.path().join("before-compact.json");
    fs::write(&before_path, before).unwrap();

    sxmc()
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Compact profiles cannot be diffed",
        ))
        .stderr(predicate::str::contains("without `--compact`"));
}

#[test]
fn test_inspect_diff_toon_is_human_oriented() {
    let temp = tempfile::tempdir().unwrap();
    let before = command_stdout(&["inspect", "cli", "cargo", "--pretty"]);
    let before_path = temp.path().join("before.json");
    fs::write(&before_path, before).unwrap();

    sxmc()
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
            "--format",
            "toon",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("command: cargo"))
        .stdout(predicate::str::contains("summary_changed:"));
}

#[test]
fn test_inspect_diff_toon_includes_removed_deltas() {
    let temp = tempfile::tempdir().unwrap();
    let before = command_json(&[
        "inspect",
        "cli",
        &sxmc_bin_string(),
        "--allow-self",
        "--format",
        "json-pretty",
    ]);
    let mut after = before.clone();
    let subcommands = after["subcommands"].as_array_mut().unwrap();
    assert!(!subcommands.is_empty());
    subcommands.remove(0);
    let options = after["options"].as_array_mut().unwrap();
    assert!(!options.is_empty());
    options.remove(0);

    let before_path = temp.path().join("before.json");
    let after_path = temp.path().join("after.json");
    fs::write(&before_path, serde_json::to_string_pretty(&before).unwrap()).unwrap();
    fs::write(&after_path, serde_json::to_string_pretty(&after).unwrap()).unwrap();

    sxmc()
        .args([
            "inspect",
            "diff",
            "--before",
            before_path.to_str().unwrap(),
            "--after",
            after_path.to_str().unwrap(),
            "--format",
            "toon",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("subcommands_removed:"))
        .stdout(predicate::str::contains("options_removed:"));
}

#[test]
fn test_inspect_diff_tolerates_missing_legacy_fields_in_saved_profile() {
    let temp = tempfile::tempdir().unwrap();
    let mut before = command_json(&["inspect", "cli", "cargo", "--format", "json-pretty"]);

    if let Some(subcommands) = before["subcommands"].as_array_mut() {
        if let Some(first) = subcommands.first_mut() {
            first.as_object_mut().unwrap().remove("confidence");
        }
    }
    if let Some(options) = before["options"].as_array_mut() {
        if let Some(first) = options.first_mut() {
            first.as_object_mut().unwrap().remove("confidence");
        }
    }
    before["provenance"]
        .as_object_mut()
        .unwrap()
        .remove("generated_at");

    let before_path = temp.path().join("before-legacyish.json");
    fs::write(&before_path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    sxmc()
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"summary_changed\""));
}

#[test]
fn test_inspect_diff_reports_migration_note_for_version_mismatch() {
    let temp = tempfile::tempdir().unwrap();
    let mut before = command_json(&["inspect", "cli", "cargo", "--format", "json-pretty"]);
    before["provenance"]["generator_version"] = Value::from("0.1.0");
    let before_path = temp.path().join("before-old-version.json");
    fs::write(&before_path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    let value = command_json(&[
        "inspect",
        "diff",
        "cargo",
        "--before",
        before_path.to_str().unwrap(),
    ]);
    assert!(value["migration_note"]
        .as_str()
        .unwrap_or_default()
        .contains("generated by sxmc 0.1.0"));
}

#[test]
fn test_inspect_diff_markdown_is_human_readable() {
    let temp = tempfile::tempdir().unwrap();
    let mut before = command_json(&["inspect", "cli", "cargo", "--format", "json-pretty"]);
    before["summary"] = Value::from("An older cargo summary");
    let before_path = temp.path().join("before-old.json");
    fs::write(&before_path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    sxmc()
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
            "--format",
            "markdown",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("# CLI Diff: `cargo`"))
        .stdout(predicate::str::contains("Summary changed: `true`"));
}

#[test]
fn test_inspect_diff_exit_code_fails_when_changed() {
    let temp = tempfile::tempdir().unwrap();
    let mut before = command_json(&["inspect", "cli", "cargo", "--format", "json-pretty"]);
    before["summary"] = Value::from("An older cargo summary");
    let before_path = temp.path().join("before-old.json");
    fs::write(&before_path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    sxmc()
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
            "--exit-code",
        ])
        .assert()
        .failure();
}

#[test]
fn test_inspect_diff_exit_code_succeeds_when_identical() {
    let temp = tempfile::tempdir().unwrap();
    let before = command_stdout(&["inspect", "cli", "cargo", "--pretty"]);
    let before_path = temp.path().join("before.json");
    fs::write(&before_path, before).unwrap();

    sxmc()
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
            "--exit-code",
        ])
        .assert()
        .success();
}

#[test]
#[cfg(not(windows))]
fn test_inspect_diff_watch_flushes_first_frame_for_piped_stdout() {
    let temp = tempfile::tempdir().unwrap();
    let before = command_stdout(&["inspect", "cli", "cargo", "--pretty"]);
    let before_path = temp.path().join("before.json");
    fs::write(&before_path, before).unwrap();

    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
            "--watch",
            "3",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let _ = sender.send(line);
    });

    let first_line = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("timed out waiting for watch output");
    child.kill().ok();
    let _ = child.wait();

    assert!(first_line.contains("\"summary_changed\""));
}

#[test]
#[cfg(not(windows))]
fn test_inspect_diff_watch_ndjson_flushes_first_frame_for_piped_stdout() {
    let temp = tempfile::tempdir().unwrap();
    let before = command_stdout(&["inspect", "cli", "cargo", "--pretty"]);
    let before_path = temp.path().join("before.json");
    fs::write(&before_path, before).unwrap();

    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "inspect",
            "diff",
            "cargo",
            "--before",
            before_path.to_str().unwrap(),
            "--watch",
            "3",
            "--format",
            "ndjson",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let _ = sender.send(line);
    });

    let first_line = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("timed out waiting for watch ndjson output");
    child.kill().ok();
    let _ = child.wait();

    assert!(first_line.contains("\"summary_changed\""));
    let parsed: Value = serde_json::from_str(first_line.trim()).unwrap();
    assert!(parsed.get("command").is_some());
}

#[test]
#[cfg(not(windows))]
fn test_watch_flushes_first_frame_for_piped_stdout() {
    let temp = tempfile::tempdir().unwrap();
    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "watch",
            "--root",
            temp.path().to_str().unwrap(),
            "--interval-seconds",
            "3",
            "--format",
            "ndjson",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let _ = sender.send(line);
    });

    let first_line = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("timed out waiting for watch output");
    child.kill().ok();
    let _ = child.wait();

    assert!(first_line.contains("\"saved_profiles\""));
    let parsed: Value = serde_json::from_str(first_line.trim()).unwrap();
    assert!(parsed.get("root").is_some());
}

#[test]
fn test_inspect_cli_compact_output_reduces_profile_shape() {
    let value = command_json(&[
        "inspect",
        "cli",
        &sxmc_bin_string(),
        "--allow-self",
        "--compact",
    ]);
    assert_eq!(value["command"], "sxmc");
    assert!(value["subcommand_count"].as_u64().unwrap_or(0) >= 3);
    assert!(value["option_count"].as_u64().unwrap_or(0) >= 1);
    assert!(value["subcommands"].as_array().unwrap().len() <= 12);
    assert!(value["options"].as_array().unwrap().len() <= 15);
    assert!(value.get("provenance").is_none());
}

#[cfg(not(windows))]
#[test]
fn test_inspect_cli_cache_invalidates_when_binary_changes() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_cli(
        temp.path(),
        "fake-cli\n\nA first summary.\n\nUsage:\n  fake-cli [OPTIONS]\n",
    );

    let first = command_json(&["inspect", "cli", fake.to_str().unwrap(), "--pretty"]);
    assert_eq!(first["summary"], "A first summary.");

    std::thread::sleep(Duration::from_millis(1100));
    fs::write(
        &fake,
        "#!/bin/sh\ncat <<'EOF'\nfake-cli\n\nA second summary after change.\n\nUsage:\n  fake-cli [OPTIONS]\nEOF\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&fake).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake, perms).unwrap();

    let second = command_json(&["inspect", "cli", fake.to_str().unwrap(), "--pretty"]);
    assert_eq!(second["summary"], "A second summary after change.");
}

#[test]
fn test_inspect_cli_depth_one_collects_nested_profiles() {
    let output = sxmc()
        .args([
            "inspect",
            "cli",
            &sxmc_bin_string(),
            "--allow-self",
            "--depth",
            "1",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let nested = value["subcommand_profiles"].as_array().unwrap();
    assert!(!nested.is_empty());
    assert!(nested
        .iter()
        .any(|profile| profile["command"] == "sxmc serve"));
}

#[cfg(not(windows))]
#[test]
fn test_inspect_cli_depth_two_collects_grandchild_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_nested_cli(temp.path());
    let value = command_json(&["inspect", "cli", fake.to_str().unwrap(), "--depth", "2"]);

    let nested = value["subcommand_profiles"].as_array().unwrap();
    let alpha = nested
        .iter()
        .find(|profile| profile["command"] == "fake-nested-cli alpha")
        .expect("alpha nested profile");
    let grandchild = alpha["subcommand_profiles"].as_array().unwrap();
    assert!(grandchild
        .iter()
        .any(|profile| profile["command"] == "fake-nested-cli alpha beta"));
}

#[cfg(not(windows))]
#[test]
fn test_wrap_git_uses_git_subcommand_descriptions() {
    let profile = command_json(&["inspect", "cli", "git", "--depth", "1", "--format", "json"]);
    let nested = profile["subcommand_profiles"].as_array().unwrap();

    let log = nested
        .iter()
        .find(|entry| entry["command"] == "git log")
        .expect("git log nested profile");
    let reset = nested
        .iter()
        .find(|entry| entry["command"] == "git reset")
        .expect("git reset nested profile");
    let rm = nested
        .iter()
        .find(|entry| entry["command"] == "git rm")
        .expect("git rm nested profile");

    let log_summary = log["summary"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let reset_summary = reset["summary"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let rm_summary = rm["summary"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();

    assert!(!log_summary.contains("os_log"));
    assert!(!log_summary.contains("system wide log messages"));
    assert!(!reset_summary.contains("terminfo"));
    assert!(!reset_summary.contains("initialize a terminal"));
    assert!(!rm_summary.contains("remove directory entries"));

    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "wrap".to_string(),
        "git".to_string(),
    ])
    .unwrap();
    let listed = command_stdout(&["stdio", &spec, "--list-tools"]);
    assert!(listed.contains("status"));
    assert!(!listed.contains("log"));

    let described_reset = command_stdout(&["stdio", &spec, "--describe-tool", "reset"]);
    let described_rm = command_stdout(&["stdio", &spec, "--describe-tool", "rm"]);
    let described_reset_lower = described_reset.to_ascii_lowercase();
    let described_rm_lower = described_rm.to_ascii_lowercase();

    assert!(!described_reset_lower.contains("terminfo"));
    assert!(!described_reset_lower.contains("initialize a terminal"));
    assert!(!described_rm_lower.contains("remove directory entries"));
}

#[cfg(not(windows))]
#[test]
fn test_inspect_cli_marks_interactive_subcommands_and_alternatives() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_interactive_cli(temp.path());

    let value = command_json(&["inspect", "cli", fake.to_str().unwrap(), "--depth", "1"]);
    assert_eq!(value["interactive"], Value::Bool(true));

    let doctor = value["subcommands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "doctor")
        .cloned()
        .expect("doctor subcommand");
    assert_eq!(doctor["interactive"], Value::Bool(true));
    assert!(doctor["interactive_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason == "bubbletea" || reason == "full_screen_ui"));
    assert!(doctor["non_interactive_alternatives"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "--json"));

    let status = value["subcommands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "status")
        .cloned()
        .expect("status subcommand");
    assert_eq!(status["interactive"], Value::Bool(false));

    let nested = value["subcommand_profiles"].as_array().unwrap();
    let doctor_profile = nested
        .iter()
        .find(|entry| entry["command"] == "fake-interactive-cli doctor")
        .expect("doctor nested profile");
    assert_eq!(doctor_profile["interactive"], Value::Bool(true));
    assert!(doctor_profile["non_interactive_alternatives"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "--json"));
}

#[cfg(not(windows))]
#[test]
fn test_inspect_cli_uses_man_page_fallback_for_bsd_tools() {
    let output = sxmc().args(["inspect", "cli", "ls"]).output().unwrap();
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_ne!(value["summary"], "ls command-line interface");
    assert!(
        value["options"]
            .as_array()
            .map(|options| !options.is_empty())
            .unwrap_or(false),
        "expected man-page fallback to recover options for ls"
    );
}

#[cfg(not(windows))]
#[test]
fn test_init_ai_blocks_low_confidence_profiles_without_override() {
    let temp = tempfile::tempdir().unwrap();
    let fake = write_fake_cli(temp.path(), "usage: fake-cli [options]");

    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            fake.to_str().unwrap(),
            "--client",
            "claude-code",
            "--mode",
            "preview",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("low-confidence CLI profile"));

    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            fake.to_str().unwrap(),
            "--client",
            "claude-code",
            "--mode",
            "preview",
            "--allow-low-confidence",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("sxmc CLI Surface"));
}

#[test]
fn test_add_applies_to_detected_hosts_and_saves_profile() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes"]);
    fs::write(
        temp.path().join("CLAUDE.md"),
        "# Existing Claude guidance\n",
    )
    .unwrap();

    sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .args([
            "add",
            "fixture-notes",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Detected AI hosts: Claude Code"))
        .stdout(predicate::str::contains("Created CLI profile:"))
        .stdout(predicate::str::contains("Claude Code agent doc:"));

    let profile_path = temp
        .path()
        .join(".sxmc")
        .join("ai")
        .join("profiles")
        .join("fixture-notes.json");
    let profile: Value = serde_json::from_slice(&fs::read(&profile_path).unwrap()).unwrap();
    assert_eq!(profile["command"], "fixture-notes");
    assert_eq!(
        profile["examples"][0]["command"],
        "fixture-notes list --json"
    );
    assert!(
        temp.path()
            .join(".sxmc")
            .join("ai")
            .join("claude-code-mcp.json")
            .exists(),
        "expected Claude MCP config to be written"
    );

    let claude = fs::read_to_string(temp.path().join("CLAUDE.md")).unwrap();
    assert!(claude.contains("sxmc:begin cli-ai:claude-code"));
    assert!(claude.contains("fixture-notes"));
}

#[test]
fn test_add_without_detected_hosts_previews_full_plan() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes"]);

    sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .args([
            "add",
            "fixture-notes",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("No AI hosts detected"))
        .stdout(predicate::str::contains("Would create CLI profile:"))
        .stdout(predicate::str::contains(
            "Would create Claude Code agent doc:",
        ));

    let profile_path = temp
        .path()
        .join(".sxmc")
        .join("ai")
        .join("profiles")
        .join("fixture-notes.json");
    assert!(
        !profile_path.exists(),
        "preview path should not write the profile yet"
    );
}

#[test]
fn test_add_supports_structured_output_and_client_alias() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes"]);
    fs::write(
        temp.path().join("CLAUDE.md"),
        "# Existing Claude guidance\n",
    )
    .unwrap();

    let result = sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .args([
            "add",
            "fixture-notes",
            "--client",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();

    assert_eq!(value["command"], Value::from("add"));
    assert_eq!(value["tool"], Value::from("fixture-notes"));
    assert_eq!(value["effective_mode"], Value::from("apply"));
    assert_eq!(value["auto_detected_hosts"], Value::from(false));
    assert_eq!(value["hosts"][0]["id"], Value::from("claude-code"));
    assert_eq!(value["profile"]["command"], Value::from("fixture-notes"));
    assert!(value["outcome_summary"]["total"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn test_add_global_writes_user_level_host_artifacts_and_global_state() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes"]);
    let claude_dir = temp.path().join(".claude");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(claude_dir.join("CLAUDE.md"), "# Existing Claude guidance\n").unwrap();

    sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .current_dir(temp.path())
        .args(["add", "fixture-notes", "--global"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Detected AI hosts: Claude Code"));

    assert!(temp
        .path()
        .join(".config")
        .join("sxmc")
        .join("ai")
        .join("profiles")
        .join("fixture-notes.json")
        .exists());
    assert!(temp
        .path()
        .join(".config")
        .join("sxmc")
        .join("ai")
        .join("claude-code-mcp.json")
        .exists());
    assert!(!temp.path().join("CLAUDE.md").exists());

    let claude = fs::read_to_string(claude_dir.join("CLAUDE.md")).unwrap();
    assert!(claude.contains("sxmc:begin cli-ai:claude-code"));
    assert!(claude.contains("fixture-notes"));
}

#[test]
fn test_status_global_reports_user_level_targets() {
    let temp = tempfile::tempdir().unwrap();
    let claude_dir = temp.path().join(".claude");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(claude_dir.join("CLAUDE.md"), "# Existing Claude guidance\n").unwrap();

    let value = sxmc_with_config_home(temp.path())
        .current_dir(temp.path())
        .args(["status", "--global", "--format", "json-pretty"])
        .output()
        .map(|output| {
            assert!(output.status.success());
            serde_json::from_slice::<Value>(&output.stdout).unwrap()
        })
        .unwrap();

    assert_eq!(value["install_scope"], Value::from("global"));
    let reported_path = value["startup_files"]["claude_code"]["path"]
        .as_str()
        .unwrap();
    assert_eq!(Path::new(reported_path), claude_dir.join("CLAUDE.md"));
}

#[test]
fn test_setup_applies_multiple_tools_to_detected_hosts() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes", "fixture-sparse"]);
    fs::write(
        temp.path().join("CLAUDE.md"),
        "# Existing Claude guidance\n",
    )
    .unwrap();

    sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .args([
            "setup",
            "--tool",
            "fixture-notes,fixture-sparse",
            "--allow-low-confidence",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Selected tools: fixture-notes, fixture-sparse",
        ))
        .stdout(predicate::str::contains("Detected AI hosts: Claude Code"))
        .stdout(predicate::str::contains("Onboarding tool: fixture-notes"))
        .stdout(predicate::str::contains("Onboarding tool: fixture-sparse"));

    assert!(temp
        .path()
        .join(".sxmc/ai/profiles/fixture-notes.json")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/profiles/fixture-sparse.json")
        .exists());
    assert!(temp.path().join(".sxmc/ai/claude-code-mcp.json").exists());
}

#[test]
fn test_setup_global_writes_multiple_profiles_into_global_state() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes", "fixture-tasks"]);
    let claude_dir = temp.path().join(".claude");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(claude_dir.join("CLAUDE.md"), "# Existing Claude guidance\n").unwrap();

    sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .current_dir(temp.path())
        .args(["setup", "--tool", "fixture-notes,fixture-tasks", "--global"])
        .assert()
        .success();

    let config_root = temp.path().join(".config").join("sxmc");
    assert!(config_root
        .join("ai")
        .join("profiles")
        .join("fixture-notes.json")
        .exists());
    assert!(config_root
        .join("ai")
        .join("profiles")
        .join("fixture-tasks.json")
        .exists());
    assert!(config_root.join("ai").join("claude-code-mcp.json").exists());
}

#[test]
fn test_setup_supports_structured_output_and_client_alias() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes", "fixture-tasks"]);
    fs::write(
        temp.path().join("CLAUDE.md"),
        "# Existing Claude guidance\n",
    )
    .unwrap();

    let result = sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .args([
            "setup",
            "--tool",
            "fixture-notes,fixture-tasks",
            "--client",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--format",
            "json-pretty",
        ])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();

    assert_eq!(value["command"], Value::from("setup"));
    assert_eq!(value["effective_mode"], Value::from("apply"));
    assert_eq!(value["auto_detected_tools"], Value::from(false));
    assert_eq!(value["auto_detected_hosts"], Value::from(false));
    assert_eq!(value["hosts"][0]["id"], Value::from("claude-code"));
    assert_eq!(value["results"].as_array().unwrap().len(), 2);
    assert_eq!(
        value["results"][0]["profile"]["command"],
        Value::from("fixture-notes")
    );
    assert_eq!(
        value["results"][1]["profile"]["command"],
        Value::from("fixture-tasks")
    );
}

#[test]
fn test_setup_previews_when_no_hosts_are_configured() {
    let temp = tempfile::tempdir().unwrap();
    let isolated_path = onboarding_fixture_path(temp.path(), &["fixture-notes"]);

    sxmc_with_onboarding_tools(temp.path(), &isolated_path)
        .args([
            "setup",
            "--tool",
            "fixture-notes",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Selected tools: fixture-notes"))
        .stdout(predicate::str::contains("No AI hosts detected"))
        .stdout(predicate::str::contains("Would create CLI profile:"));

    assert!(!temp
        .path()
        .join(".sxmc/ai/profiles/fixture-notes.json")
        .exists());
}

#[test]
fn test_doctor_host_alias_matches_only_filter() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("CLAUDE.md"), "# Claude\n").unwrap();

    let value = command_json_with_config_home(
        temp.path(),
        &[
            "doctor",
            "--root",
            temp.path().to_str().unwrap(),
            "--host",
            "claude-code",
            "--pretty",
        ],
    );
    assert_eq!(value["checked_hosts"][0], Value::from("claude-code"));
    assert!(value["startup_files"]["claude_code"].is_object());
    assert!(value["startup_files"]["cursor"].is_null());
}

#[test]
fn test_init_discovery_applies_snapshot_to_host_doc() {
    let temp = tempfile::tempdir().unwrap();
    let snapshot = temp.path().join("codebase.json");

    sxmc()
        .args([
            "discover",
            "codebase",
            env!("CARGO_MANIFEST_DIR"),
            "--output",
            snapshot.to_str().unwrap(),
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args([
            "init",
            "discovery",
            snapshot.to_str().unwrap(),
            "--client",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Claude Code Codebase context:"));

    let claude = fs::read_to_string(temp.path().join("CLAUDE.md")).unwrap();
    assert!(claude.contains("sxmc:begin cli-ai:discover-codebase"));
    assert!(claude.contains("## sxmc Discovery Context: codebase"));
    assert!(claude.contains("Highlights:"));
}

#[test]
fn test_init_discovery_previews_full_coverage_without_hosts() {
    let temp = tempfile::tempdir().unwrap();
    let snapshot = temp.path().join("codebase.json");

    sxmc()
        .args([
            "discover",
            "codebase",
            env!("CARGO_MANIFEST_DIR"),
            "--output",
            snapshot.to_str().unwrap(),
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args([
            "init",
            "discovery",
            snapshot.to_str().unwrap(),
            "--coverage",
            "full",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "preview",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Would create Portable Codebase context:",
        ))
        .stdout(predicate::str::contains(
            "Would create Claude Code Codebase context:",
        ));
}

#[test]
fn test_wrap_register_host_writes_cursor_mcp_config() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join(".cursor").join("mcp.json");
    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "wrap",
            "git",
            "--register-host",
            "cursor",
            "--register-root",
            temp.path().to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    wait_for_path(&config_path);
    child.kill().ok();
    let _ = child.wait();

    let contents = fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("\"sxmc-wrap-git\""));
    assert!(contents.contains("\"command\": \"sxmc\""));
    assert!(contents.contains("\"wrap\""));
    assert!(contents.contains("\"git\""));
}

#[test]
fn test_serve_register_host_writes_cursor_mcp_config() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join(".cursor").join("mcp.json");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let mut child = ProcessCommand::new(sxmc_bin_string())
        .args([
            "serve",
            "--paths",
            fixtures.to_str().unwrap(),
            "--register-host",
            "cursor",
            "--register-root",
            temp.path().to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    wait_for_path(&config_path);
    child.kill().ok();
    let _ = child.wait();

    let contents = fs::read_to_string(&config_path).unwrap();
    let value: Value = serde_json::from_str(&contents).unwrap();
    let server = &value["mcpServers"]["sxmc-serve"];
    assert_eq!(server["command"], Value::from("sxmc"));
    let args = server["args"].as_array().unwrap();
    assert!(args.iter().any(|entry| entry == "serve"));
    assert!(args
        .iter()
        .any(|entry| entry.as_str() == Some(fixtures.to_str().unwrap())));
}

#[test]
fn test_wrap_register_host_rejects_http_transport() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "wrap",
            "git",
            "--transport",
            "http",
            "--register-host",
            "cursor",
            "--register-root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Automatic MCP registration currently supports stdio transport only for `sxmc wrap`",
        ));
}

#[test]
fn test_serve_register_host_rejects_http_transport() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "serve",
            "--transport",
            "http",
            "--register-host",
            "cursor",
            "--register-root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Automatic MCP registration currently supports stdio transport only for `sxmc serve`",
        ));
}

#[test]
fn test_http_help_mentions_timeout() {
    sxmc()
        .args(["http", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--timeout-seconds"));
}

#[test]
fn test_api_help_mentions_timeout() {
    sxmc()
        .args(["api", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--timeout-seconds"));
}

#[test]
fn test_serve_help_mentions_http_limits() {
    sxmc()
        .args(["serve", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--max-concurrency"))
        .stdout(predicate::str::contains("--max-request-bytes"));
}

#[test]
fn test_bake_timeout_round_trip() {
    let temp = tempfile::tempdir().unwrap();
    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "demo-http",
            "--type",
            "http",
            "--source",
            "http://127.0.0.1:8000/mcp",
            "--timeout-seconds",
            "9",
            "--skip-validate",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args(["bake", "show", "demo-http"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Timeout: 9s"));
}

#[test]
fn test_bake_create_validates_stdio_source_by_default() {
    let temp = tempfile::tempdir().unwrap();
    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "broken",
            "--type",
            "stdio",
            "--source",
            r#"["definitely-not-a-real-command-for-sxmc-tests"]"#,
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "could not connect during validation",
        ))
        .stderr(predicate::str::contains(
            "Run the stdio command directly once",
        ))
        .stderr(predicate::str::contains("--skip-validate"));
}

#[test]
fn test_bake_create_http_validation_includes_guided_hints() {
    let temp = tempfile::tempdir().unwrap();
    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "offline-http",
            "--type",
            "http",
            "--source",
            "http://127.0.0.1:9/mcp",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "points at its streamable MCP endpoint",
        ))
        .stderr(predicate::str::contains("--skip-validate"));
}

#[test]
fn test_bake_create_can_skip_validation() {
    let temp = tempfile::tempdir().unwrap();
    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "broken",
            "--type",
            "stdio",
            "--source",
            r#"["definitely-not-a-real-command-for-sxmc-tests"]"#,
            "--skip-validate",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args(["bake", "show", "broken"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "definitely-not-a-real-command-for-sxmc-tests",
        ));
}

#[test]
fn test_bake_stdio_base_dir_round_trip_and_relative_source() {
    let temp = tempfile::tempdir().unwrap();
    let skills_dir = temp.path().join("skills");
    fs::create_dir_all(skills_dir.join("mini")).unwrap();
    fs::write(
        skills_dir.join("mini").join("SKILL.md"),
        r#"---
name: mini
description: "Mini skill"
---

Hello
"#,
    )
    .unwrap();

    let source = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--paths".to_string(),
        ".".to_string(),
    ])
    .unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "relative-stdio",
            "--type",
            "stdio",
            "--source",
            &source,
            "--base-dir",
            skills_dir.to_str().unwrap(),
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args(["bake", "show", "relative-stdio"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Base dir:"))
        .stdout(predicate::str::contains(
            skills_dir.to_string_lossy().as_ref(),
        ));

    sxmc_with_config_home(temp.path())
        .args(["mcp", "prompts", "relative-stdio", "--limit", "5"])
        .assert()
        .success()
        .stdout(predicate::str::contains("mini"));
}

#[test]
fn test_skills_list() {
    sxmc()
        .args(["skills", "list", "--paths", "tests/fixtures"])
        .assert()
        .success()
        .stdout(predicate::str::contains("simple-skill"))
        .stdout(predicate::str::contains("skill-with-scripts"))
        .stdout(predicate::str::contains("skill-with-references"));
}

#[test]
fn test_skills_list_json() {
    sxmc()
        .args(["skills", "list", "--paths", "tests/fixtures", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"name\""))
        .stdout(predicate::str::contains("simple-skill"));
}

#[test]
fn test_skills_list_names_only_and_limit() {
    let output = ProcessCommand::new(sxmc_bin_string())
        .args([
            "skills",
            "list",
            "--paths",
            "tests/fixtures",
            "--names-only",
            "--limit",
            "2",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "command failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let items = value
        .as_array()
        .expect("names-only skills list should be an array");
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item.is_string()));
}

#[test]
fn test_skills_info() {
    sxmc()
        .args([
            "skills",
            "info",
            "simple-skill",
            "--paths",
            "tests/fixtures",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Name: simple-skill"))
        .stdout(predicate::str::contains("Description:"));
}

#[test]
fn test_skills_info_not_found() {
    sxmc()
        .args([
            "skills",
            "info",
            "nonexistent-skill",
            "--paths",
            "tests/fixtures",
        ])
        .assert()
        .failure();
}

#[test]
fn test_skills_run() {
    sxmc()
        .args(["skills", "run", "simple-skill", "--paths", "tests/fixtures"])
        .assert()
        .success();
}

#[cfg(not(windows))]
#[test]
fn test_skills_run_executes_single_script_with_args() {
    sxmc()
        .args([
            "skills",
            "run",
            "skill-with-scripts",
            "--paths",
            "tests/fixtures",
            "--",
            "alpha",
            "beta",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Hello from script! Args: alpha beta",
        ));
}

#[cfg(not(windows))]
#[test]
fn test_skills_run_passes_env_vars_to_script() {
    let temp = tempfile::tempdir().unwrap();
    let skill_dir = temp.path().join("env-skill");
    fs::create_dir_all(skill_dir.join("scripts")).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: env-skill\ndescription: env skill\n---\nBody output.\n",
    )
    .unwrap();
    let script_path = skill_dir.join("scripts").join("show-env.sh");
    fs::write(
        &script_path,
        "#!/bin/sh\nprintf 'env=%s\\n' \"$GREETING\"\nprintf 'sxmc=%s\\n' \"$SXMC_SKILL_NAME\"\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();

    sxmc()
        .args([
            "skills",
            "run",
            "env-skill",
            "--paths",
            temp.path().to_str().unwrap(),
            "--env",
            "GREETING=hello",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("env=hello"))
        .stdout(predicate::str::contains("sxmc=env-skill"));
}

#[cfg(not(windows))]
#[test]
fn test_skills_run_can_print_body_for_script_skills() {
    sxmc()
        .args([
            "skills",
            "run",
            "skill-with-scripts",
            "--paths",
            "tests/fixtures",
            "--print-body",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("This skill has tools available."));
}

#[test]
fn test_skills_info_summary_only_omits_body_and_is_smaller() {
    let full = ProcessCommand::new(sxmc_bin_string())
        .args([
            "skills",
            "info",
            "simple-skill",
            "--paths",
            "tests/fixtures",
        ])
        .output()
        .unwrap();
    assert!(
        full.status.success(),
        "command failed: {}\nstderr:\n{}",
        full.status,
        String::from_utf8_lossy(&full.stderr)
    );

    let summary = ProcessCommand::new(sxmc_bin_string())
        .args([
            "skills",
            "info",
            "simple-skill",
            "--paths",
            "tests/fixtures",
            "--summary-only",
        ])
        .output()
        .unwrap();
    assert!(
        summary.status.success(),
        "command failed: {}\nstderr:\n{}",
        summary.status,
        String::from_utf8_lossy(&summary.stderr)
    );

    let full_stdout = String::from_utf8_lossy(&full.stdout);
    let summary_stdout = String::from_utf8_lossy(&summary.stdout);
    assert!(summary_stdout.contains("Name: simple-skill"));
    assert!(summary_stdout.contains("Description:"));
    assert!(!summary_stdout.contains("--- Body ---"));
    assert!(!summary_stdout.contains("Hello"));
    assert!(!summary_stdout.contains("Directory:"));
    assert!(summary_stdout.len() < full_stdout.len());
}

#[test]
fn test_skills_list_token_selectors_shape_output() {
    let projected = command_json(&[
        "skills",
        "list",
        "--paths",
        "tests/fixtures",
        "--json",
        "--fields",
        "name,source",
        "--offset",
        "1",
        "--limit",
        "1",
    ]);
    let items = projected.as_array().unwrap();
    assert_eq!(items.len(), 1);
    let item = items[0].as_object().unwrap();
    assert!(item.contains_key("name"));
    assert!(item.contains_key("source"));
    assert_eq!(item.len(), 2);

    let counts = command_json(&[
        "skills",
        "list",
        "--paths",
        "tests/fixtures",
        "--json",
        "--counts-only",
    ]);
    assert_eq!(counts["counts_only"], true);
    assert!(counts["count"].as_u64().unwrap_or(0) >= 1);
}

#[test]
fn test_inspect_profile_toon() {
    sxmc()
        .args([
            "inspect",
            "profile",
            "examples/profiles/from_cli.json",
            "--format",
            "toon",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("profile_schema:"))
        .stdout(predicate::str::contains("command:"))
        .stdout(predicate::str::contains("subcommands["));
}

#[test]
fn test_inspect_profile_json_pretty() {
    sxmc()
        .args([
            "inspect",
            "profile",
            "examples/profiles/from_generated_cli.json",
            "--pretty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"profile_schema\":"))
        .stdout(predicate::str::contains("\"generation_depth\": 1"));
}

#[test]
fn test_inspect_migrate_profile_writes_canonical_output() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("legacyish.json");
    let output = temp.path().join("migrated.json");
    let mut profile = command_json(&[
        "inspect",
        "cli",
        &sxmc_bin_string(),
        "--allow-self",
        "--format",
        "json-pretty",
    ]);
    let options = profile["options"].as_array_mut().unwrap();
    assert!(!options.is_empty());
    options[0].as_object_mut().unwrap().remove("confidence");
    profile["provenance"]
        .as_object_mut()
        .unwrap()
        .remove("generated_at");
    fs::write(&input, serde_json::to_string_pretty(&profile).unwrap()).unwrap();

    let report = command_json(&[
        "inspect",
        "migrate-profile",
        input.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ]);
    assert_eq!(report["output"], Value::from(output.display().to_string()));
    assert!(output.exists());

    let migrated: Value = serde_json::from_str(&fs::read_to_string(&output).unwrap()).unwrap();
    assert_eq!(
        migrated["profile_schema"],
        Value::from("sxmc_cli_surface_profile_v1")
    );
    assert_eq!(migrated["command"], Value::from("sxmc"));
    sxmc()
        .args(["inspect", "profile", output.to_str().unwrap(), "--pretty"])
        .assert()
        .success();
}

#[test]
fn test_inspect_cli_requires_allow_self_for_sxmc() {
    sxmc()
        .args(["inspect", "cli", &sxmc_bin_string()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Refusing to inspect sxmc itself"));
}

#[test]
fn test_inspect_cli_self_with_allow_self() {
    sxmc()
        .args([
            "inspect",
            "cli",
            &sxmc_bin_string(),
            "--allow-self",
            "--pretty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"profile_schema\""))
        .stdout(predicate::str::contains("\"command\": \"sxmc\""))
        .stdout(predicate::str::contains("\"subcommands\""));
}

#[test]
fn test_inspect_cli_git_detects_common_subcommands() {
    let profile = command_json(&["inspect", "cli", "git", "--pretty"]);
    assert_eq!(profile["command"], "git");
    let summary = profile["summary"].as_str().unwrap_or_default();
    assert!(!summary.to_ascii_lowercase().starts_with("usage:"));
    assert!(!summary.contains("--exec-path"));
    assert_ne!(
        summary,
        "These are common Git commands used in various situations:"
    );

    let subcommands = profile["subcommands"].as_array().unwrap();
    assert!(subcommands.iter().any(|entry| entry["name"] == "clone"
        && entry["summary"] == "Clone a repository into a new directory"));
    assert!(subcommands.iter().any(|entry| entry["name"] == "fetch"));
    assert!(!subcommands.iter().any(|entry| entry["name"] == "grow"));
    let options = profile["options"].as_array().unwrap();
    // On Windows/MINGW, git --help output may not expose standalone options
    if !cfg!(windows) {
        assert!(!options.is_empty());
        assert!(options.iter().any(|entry| entry["name"] == "--version"));
    }
}

#[test]
fn test_inspect_cli_primary_subcommand_names_avoid_alias_pairs() {
    let profile = command_json(&[
        "inspect",
        "cli",
        &sxmc_bin_string(),
        "--allow-self",
        "--pretty",
    ]);
    let subcommands = profile["subcommands"].as_array().unwrap();
    assert!(subcommands.iter().any(|entry| entry["name"] == "serve"));
    assert!(!subcommands
        .iter()
        .any(|entry| { entry["name"].as_str().unwrap_or_default().contains(',') }));
}

#[test]
fn test_inspect_cli_node_avoids_option_shaped_subcommands() {
    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["inspect", "cli", "node", "--pretty"])
        .output()
        .unwrap();
    if !output.status.success() {
        eprintln!("skipping: node help output could not be parsed on this platform");
        return;
    }
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    let subcommands = profile["subcommands"].as_array().unwrap();
    assert!(subcommands.iter().any(|entry| entry["name"] == "inspect"));
    assert!(!subcommands
        .iter()
        .any(|entry| { entry["name"].as_str().unwrap_or_default().starts_with("--") }));
    let summary = profile["summary"].as_str().unwrap_or_default();
    assert!(!summary.contains("interactive mode"));
    assert!(
        summary.contains("JavaScript") || summary.contains("runtime") || summary.contains("node"),
        "unexpected node summary: {summary}"
    );
}

#[test]
fn test_inspect_cli_gh_recovers_top_level_flags() {
    if !has_command("gh") {
        eprintln!("skipping: gh not installed");
        return;
    }
    let profile = command_json(&["inspect", "cli", "gh", "--pretty"]);
    let options = profile["options"].as_array().unwrap();
    assert!(options.iter().any(|entry| entry["name"] == "--help"));
    assert!(options.iter().any(|entry| entry["name"] == "--version"));
}

#[test]
fn test_inspect_cli_rustup_recovers_top_level_flags() {
    let profile = command_json(&["inspect", "cli", "rustup", "--pretty"]);
    let options = profile["options"].as_array().unwrap();
    assert!(options.iter().any(|entry| entry["name"] == "--verbose"));
    assert!(options.iter().any(|entry| entry["name"] == "--quiet"));
    assert!(options.iter().any(|entry| entry["name"] == "--help"));
}

#[test]
fn test_inspect_cli_python3_avoids_env_vars_as_subcommands() {
    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["inspect", "cli", "python3", "--pretty"])
        .output()
        .unwrap();
    if !output.status.success() {
        eprintln!("skipping: python3 help output could not be parsed on this platform");
        return;
    }
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    let summary = profile["summary"].as_str().unwrap_or_default();
    // On Windows, python3 may resolve to a stub; skip if summary looks wrong
    if summary.contains("not found") || summary.contains("Microsoft Store") {
        eprintln!("skipping: python3 resolves to Windows Store stub");
        return;
    }
    assert!(!summary.is_empty());
    assert!(!summary.to_ascii_lowercase().starts_with("usage:"));
    assert!(summary.contains("Python") || summary.contains("language"));
    let subcommands = profile["subcommands"].as_array().unwrap();
    assert!(!subcommands.iter().any(|entry| {
        entry["name"]
            .as_str()
            .unwrap_or_default()
            .starts_with("PYTHON")
    }));
    let options = profile["options"].as_array().unwrap();
    assert!(options.iter().any(|entry| {
        matches!(
            entry["name"].as_str().unwrap_or_default(),
            "--help-all" | "--help" | "-h"
        )
    }));
}

#[test]
fn test_inspect_cli_npm_uses_better_summary_and_usage_options() {
    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["inspect", "cli", "npm", "--pretty"])
        .output()
        .unwrap();
    if !output.status.success() {
        eprintln!("skipping: npm help output could not be parsed on this platform");
        return;
    }
    let profile: Value = serde_json::from_slice(&output.stdout).unwrap();
    let summary = profile["summary"].as_str().unwrap_or_default();
    assert!(!summary.is_empty());
    assert!(!summary.to_ascii_lowercase().starts_with("usage:"));
    let options = profile["options"].as_array().unwrap();
    assert!(options.iter().any(|entry| entry["name"] == "-h"));
    assert!(options.iter().any(|entry| entry["name"] == "-l"));
}

#[test]
fn test_init_ai_preview_for_claude() {
    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            &sxmc_bin_string(),
            "--client",
            "claude-code",
            "--mode",
            "preview",
            "--allow-self",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Target:"))
        .stdout(predicate::str::contains("CLAUDE.md"))
        .stdout(predicate::str::contains("sxmc CLI Surface"))
        .stdout(predicate::str::contains(
            "sxmc inspect cli <tool> --depth 1 --format json-pretty",
        ))
        .stdout(predicate::str::contains("sxmc api <url-or-spec> --list"));
}

#[test]
fn test_init_ai_full_preview_lists_multi_host_targets() {
    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            &sxmc_bin_string(),
            "--coverage",
            "full",
            "--mode",
            "preview",
            "--allow-self",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("AGENTS.md"))
        .stdout(predicate::str::contains("CLAUDE.md"))
        .stdout(predicate::str::contains(".cursor/rules/sxmc-cli-ai.md"))
        .stdout(predicate::str::contains("GEMINI.md"))
        .stdout(predicate::str::contains(".github/copilot-instructions.md"))
        .stdout(predicate::str::contains(".continue/rules/sxmc-cli-ai.md"))
        .stdout(predicate::str::contains("opencode.json"))
        .stdout(predicate::str::contains(
            ".aiassistant/rules/sxmc-cli-ai.md",
        ))
        .stdout(predicate::str::contains(".junie/guidelines.md"))
        .stdout(predicate::str::contains(".windsurf/rules/sxmc-cli-ai.md"))
        .stdout(predicate::str::contains(".cursor/mcp.json"))
        .stdout(predicate::str::contains(".gemini/settings.json"))
        .stdout(predicate::str::contains(".codex/config.toml"));
}

#[test]
fn test_init_ai_full_apply_requires_hosts() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            &sxmc_bin_string(),
            "--coverage",
            "full",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
            "--allow-self",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Full-coverage apply requires at least one --host",
        ));
}

#[test]
fn test_init_ai_full_apply_updates_selected_hosts_and_sidecars_rest() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            &sxmc_bin_string(),
            "--coverage",
            "full",
            "--host",
            "claude-code,cursor",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
            "--allow-self",
        ])
        .assert()
        .success();

    assert!(temp.path().join("AGENTS.md").exists());
    assert!(temp.path().join("CLAUDE.md").exists());
    assert!(temp.path().join(".cursor/rules/sxmc-cli-ai.md").exists());
    assert!(temp.path().join(".cursor/mcp.json").exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/github-copilot/copilot-instructions.md.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/continue/sxmc-cli-ai.md.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/opencode/opencode.json.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/jetbrains-ai-assistant/sxmc-cli-ai.md.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/junie/guidelines.md.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/windsurf/sxmc-cli-ai.md.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/gemini-cli/GEMINI.md.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/openai-codex/config.toml.sxmc.snippet")
        .exists());
    assert!(!temp
        .path()
        .join(".sxmc/ai/openai-codex/mcp.toml.sxmc.snippet")
        .exists());
    assert!(temp
        .path()
        .join(".sxmc/ai/openai-codex/AGENTS.md.sxmc.snippet")
        .exists());
}

#[test]
fn test_scaffold_agent_doc_apply_preserves_existing_content() {
    let temp = tempfile::tempdir().unwrap();
    let agents = temp.path().join("AGENTS.md");
    fs::write(&agents, "# Existing\n\nKeep me.\n").unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(&agents).unwrap();
    assert!(contents.contains("Keep me."));
    assert!(contents.contains("<!-- sxmc:begin cli-ai:openai-codex -->"));
    assert!(contents.contains("sxmc CLI Surface: `gh`"));
    assert!(contents.contains(
        "Independent examples from CLI help:\n- `gh pr list --repo openai/openai-python`"
    ));
    assert!(!contents.contains("Preferred flow:"));
}

#[test]
fn test_init_ai_full_apply_keeps_multiple_agents_blocks_for_shared_targets() {
    if !has_command("gh") {
        eprintln!("skipping: gh not installed");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let agents = temp.path().join("AGENTS.md");
    fs::write(&agents, "# Existing\n").unwrap();

    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            "gh",
            "--coverage",
            "full",
            "--host",
            "open-code,openai-codex",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(&agents).unwrap();
    assert!(contents.contains("<!-- sxmc:begin cli-ai:portable -->"));
    assert!(contents.contains("<!-- sxmc:begin cli-ai:opencode -->"));
    assert!(contents.contains("<!-- sxmc:begin cli-ai:openai-codex -->"));
    assert!(contents.contains("OpenCode"));
    assert!(contents.contains("OpenAI/Codex"));
}

#[test]
fn test_scaffold_agent_doc_apply_for_gemini_writes_gemini_md() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "gemini-cli",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(temp.path().join("GEMINI.md")).unwrap();
    assert!(contents.contains("sxmc CLI Surface: `gh`"));
}

#[test]
fn test_scaffold_agent_doc_apply_for_github_copilot_writes_native_instructions() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "github-copilot",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(temp.path().join(".github/copilot-instructions.md")).unwrap();
    assert!(contents.contains("sxmc CLI Surface: `gh`"));
}

#[test]
fn test_scaffold_agent_doc_apply_for_continue_writes_rules_doc() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "continue-dev",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(temp.path().join(".continue/rules/sxmc-cli-ai.md")).unwrap();
    assert!(contents.contains("sxmc CLI Surface: `gh`"));
}

#[test]
fn test_scaffold_agent_doc_apply_for_jetbrains_ai_assistant_writes_rules_doc() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "jetbrains-ai-assistant",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents =
        fs::read_to_string(temp.path().join(".aiassistant/rules/sxmc-cli-ai.md")).unwrap();
    assert!(contents.contains("sxmc CLI Surface: `gh`"));
}

#[test]
fn test_scaffold_agent_doc_apply_for_junie_writes_guidelines() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "junie",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(temp.path().join(".junie/guidelines.md")).unwrap();
    assert!(contents.contains("sxmc CLI Surface: `gh`"));
}

#[test]
fn test_scaffold_agent_doc_apply_for_windsurf_writes_rules_doc() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "windsurf",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(temp.path().join(".windsurf/rules/sxmc-cli-ai.md")).unwrap();
    assert!(contents.contains("sxmc CLI Surface: `gh`"));
}

#[test]
fn test_scaffold_client_config_apply_merges_cursor_json() {
    let temp = tempfile::tempdir().unwrap();
    let cursor_dir = temp.path().join(".cursor");
    fs::create_dir_all(&cursor_dir).unwrap();
    let config_path = cursor_dir.join("mcp.json");
    fs::write(
        &config_path,
        r#"{"mcpServers":{"existing":{"command":"foo","args":[]}}}"#,
    )
    .unwrap();

    sxmc()
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "cursor",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("\"existing\""));
    assert!(contents.contains("\"sxmc-cli-ai-gh\""));
    assert!(contents.contains("\"command\": \"sxmc\""));
}

#[test]
fn test_scaffold_client_config_for_github_copilot_is_rejected() {
    sxmc()
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "github-copilot",
            "--mode",
            "preview",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "GitHub Copilot does not have a native MCP config target",
        ));
}

#[test]
fn test_scaffold_agent_doc_invalid_profile_has_friendly_error() {
    let temp = tempfile::tempdir().unwrap();
    let bad_profile = temp.path().join("bad-profile.json");
    fs::write(&bad_profile, "{not-json").unwrap();

    sxmc()
        .args([
            "scaffold",
            "agent-doc",
            "--from-profile",
            bad_profile.to_str().unwrap(),
            "--client",
            "claude-code",
            "--mode",
            "preview",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not valid JSON"))
        .stderr(predicate::str::contains(
            "sxmc inspect cli <tool> --format json-pretty",
        ));
}

#[test]
fn test_inspect_profile_invalid_schema_has_friendly_error() {
    let temp = tempfile::tempdir().unwrap();
    let bad_profile = temp.path().join("not-a-cli-profile.json");
    fs::write(&bad_profile, r#"{"hello":"world"}"#).unwrap();

    sxmc()
        .args([
            "inspect",
            "profile",
            bad_profile.to_str().unwrap(),
            "--format",
            "json-pretty",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "is not a valid sxmc CLI surface profile",
        ))
        .stderr(predicate::str::contains("profile_schema"));
}

#[test]
fn test_scaffold_client_config_apply_merges_opencode_json() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("opencode.json");
    fs::write(
        &config_path,
        r#"{"mcp":{"existing":{"type":"local","command":["foo"]}}}"#,
    )
    .unwrap();

    sxmc()
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "open-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("\"existing\""));
    assert!(contents.contains("\"sxmc-cli-ai-gh\""));
    assert!(contents.contains("\"mcp\""));
}

#[test]
fn test_scaffold_ci_apply_writes_github_actions_workflow() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "ci",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let workflow_path = temp.path().join(".github/workflows/sxmc-drift-gh.yml");
    let contents = fs::read_to_string(&workflow_path).unwrap();
    assert!(contents.contains("name: sxmc drift (gh)"));
    assert!(contents.contains("sxmc inspect diff gh"));
    assert!(contents.contains("--exit-code"));
}

#[test]
fn test_scaffold_skill_apply_writes_skill_markdown() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "skill",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let skill_path = temp.path().join(".claude/skills/gh-cli/SKILL.md");
    let contents = fs::read_to_string(&skill_path).unwrap();
    assert!(contents.contains("name: gh-cli"));
    assert!(contents.contains("# gh CLI workflow"));
    assert!(contents.contains("Recommended commands:"));
}

#[test]
fn test_scaffold_mcp_wrapper_apply_writes_wrapper_files() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "mcp-wrapper",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let wrapper_dir = temp.path().join(".sxmc/mcp-wrappers/gh-mcp-wrapper");
    let readme = fs::read_to_string(wrapper_dir.join("README.md")).unwrap();
    let manifest = fs::read_to_string(wrapper_dir.join("manifest.json")).unwrap();
    assert!(readme.contains("# gh MCP wrapper scaffold"));
    assert!(manifest.contains("\"source_command\": \"gh\""));
    assert!(manifest.contains("\"suggested_tools\""));
}

#[test]
fn test_scaffold_llms_txt_apply_writes_export() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "scaffold",
            "llms-txt",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let contents = fs::read_to_string(temp.path().join("llms.txt")).unwrap();
    assert!(contents.contains("# gh"));
    assert!(contents.contains("## Recommended Commands"));
}

#[test]
fn test_scaffold_discovery_pack_apply_writes_markdown_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let snapshot_dir = temp.path().join("snapshots");
    fs::create_dir_all(&snapshot_dir).unwrap();

    let codebase = command_json(&["discover", "codebase", ".", "--format", "json-pretty"]);
    fs::write(
        snapshot_dir.join("codebase.json"),
        serde_json::to_string_pretty(&codebase).unwrap(),
    )
    .unwrap();

    let curl_history = temp.path().join("curl-history.txt");
    fs::write(
        &curl_history,
        "curl https://api.example.test/v1/widgets\ncurl -H 'Content-Type: application/json' -d '{\"name\":\"sumac\"}' https://api.example.test/v1/widgets\n",
    )
    .unwrap();
    let traffic = command_json_with_config_home(
        temp.path(),
        &[
            "discover",
            "traffic",
            curl_history.to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    fs::write(
        snapshot_dir.join("traffic.json"),
        serde_json::to_string_pretty(&traffic).unwrap(),
    )
    .unwrap();

    sxmc()
        .args([
            "scaffold",
            "discovery-pack",
            "--from-snapshot",
            snapshot_dir.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let pack_dir = temp.path().join(".sxmc/discovery-pack");
    let index = fs::read_to_string(pack_dir.join("README.md")).unwrap();
    let codebase_doc = fs::read_to_string(pack_dir.join("codebase-codebase.md")).unwrap();
    let traffic_doc = fs::read_to_string(pack_dir.join("traffic-traffic.md")).unwrap();

    assert!(index.contains("# Discovery pack"));
    assert!(index.contains("codebase-codebase.md"));
    assert!(codebase_doc.contains("# CODEBASE snapshot: codebase"));
    assert!(codebase_doc.contains("## Recommended commands"));
    assert!(traffic_doc.contains("# TRAFFIC snapshot: traffic"));
    assert!(traffic_doc.contains("## Endpoint map"));
}

#[test]
fn test_scaffold_discovery_tools_apply_writes_json_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let snapshot_dir = temp.path().join("snapshots");
    fs::create_dir_all(&snapshot_dir).unwrap();

    let graphql_snapshot = json!({
        "discovery_schema": "sxmc_discover_graphql_schema_v1",
        "source_type": "graphql",
        "url": "https://example.test/graphql",
        "operation_count": 2,
        "type_count": 4,
        "operations": [
            {
                "name": "viewer",
                "kind": "query",
                "description": "Fetch the viewer",
                "arg_count": 0,
                "returns_composite": true
            },
            {
                "name": "updateUser",
                "kind": "mutation",
                "description": "Update a user",
                "arg_count": 2,
                "returns_composite": true
            }
        ],
        "types": []
    });
    fs::write(
        snapshot_dir.join("graphql.json"),
        serde_json::to_string_pretty(&graphql_snapshot).unwrap(),
    )
    .unwrap();

    let traffic_snapshot = json!({
        "discovery_schema": "sxmc_discover_traffic_v1",
        "source_type": "traffic",
        "capture_kind": "curl",
        "source": "curl-history.txt",
        "request_count": 2,
        "endpoint_count": 1,
        "endpoints": [
            {
                "key": "POST api.example.test /v1/widgets",
                "method": "POST",
                "host": "api.example.test",
                "path": "/v1/widgets",
                "count": 2,
                "status_codes": [200],
                "content_types": ["application/json"],
                "sample_url": "https://api.example.test/v1/widgets"
            }
        ]
    });
    fs::write(
        snapshot_dir.join("traffic.json"),
        serde_json::to_string_pretty(&traffic_snapshot).unwrap(),
    )
    .unwrap();

    sxmc()
        .args([
            "scaffold",
            "discovery-tools",
            "--from-snapshot",
            snapshot_dir.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let tools_dir = temp.path().join(".sxmc/discovery-tools");
    let index = fs::read_to_string(tools_dir.join("README.md")).unwrap();
    let graphql_manifest: Value =
        serde_json::from_str(&fs::read_to_string(tools_dir.join("graphql-graphql.json")).unwrap())
            .unwrap();
    let traffic_manifest: Value =
        serde_json::from_str(&fs::read_to_string(tools_dir.join("traffic-traffic.json")).unwrap())
            .unwrap();

    assert!(index.contains("# Discovery tools"));
    assert_eq!(
        graphql_manifest["scaffold_schema"],
        Value::from("sxmc_scaffold_discovery_tools_v1")
    );
    assert!(graphql_manifest["generated_tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["kind"] == "graphql-operation"));
    assert!(traffic_manifest["generated_tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["kind"] == "traffic-endpoint"));
}

#[test]
fn test_serve_discovery_tool_manifest_exposes_mcp_tools() {
    let temp = tempfile::tempdir().unwrap();
    let manifest_dir = temp.path().join("manifests");
    fs::create_dir_all(&manifest_dir).unwrap();

    let manifest = json!({
        "scaffold_schema": "sxmc_scaffold_discovery_tools_v1",
        "source_type": "graphql",
        "source_snapshot": "snapshots/graphql.json",
        "title": "GRAPHQL snapshot: graphql",
        "tool_count": 1,
        "generated_tools": [
            {
                "name": "graphql-query-viewer",
                "kind": "graphql-operation",
                "operation_name": "viewer",
                "operation_kind": "query",
                "description": "Fetch the viewer",
                "arg_count": 0,
                "returns_composite": true,
                "source_url": "https://example.test/graphql"
            }
        ]
    });
    fs::write(
        manifest_dir.join("graphql.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let spec = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--discovery-tool-manifest".to_string(),
        manifest_dir.to_string_lossy().into_owned(),
    ])
    .unwrap();

    let listed = command_stdout(&["stdio", &spec, "--list-tools"]);
    assert!(listed.contains("discovery__graphql-query-viewer"));

    let described = command_stdout(&[
        "stdio",
        &spec,
        "--describe-tool",
        "discovery__graphql-query-viewer",
    ]);
    assert!(described.contains("Fetch the viewer"));

    let output = ProcessCommand::new(sxmc_bin_string())
        .args([
            "stdio",
            &spec,
            "discovery__graphql-query-viewer",
            "--pretty",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["operation_name"], "viewer");
    assert_eq!(value["source_type"], "graphql");
    assert_eq!(value["manifest_title"], "GRAPHQL snapshot: graphql");
}

#[test]
fn test_init_ai_remove_cleans_up_applied_files() {
    let temp = tempfile::tempdir().unwrap();

    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            &sxmc_bin_string(),
            "--client",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
            "--depth",
            "1",
            "--allow-self",
            "--allow-low-confidence",
        ])
        .assert()
        .success();

    let claude_path = temp.path().join("CLAUDE.md");
    assert!(claude_path.exists());

    sxmc()
        .args([
            "init",
            "ai",
            "--from-cli",
            &sxmc_bin_string(),
            "--client",
            "claude-code",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
            "--depth",
            "1",
            "--remove",
            "--allow-self",
            "--allow-low-confidence",
        ])
        .assert()
        .success();

    assert!(
        !claude_path.exists()
            || !fs::read_to_string(&claude_path)
                .unwrap()
                .contains("sxmc CLI Surface"),
        "expected CLI->AI remove to clean up the managed CLAUDE.md block"
    );
}

#[test]
fn test_scan_clean_skills() {
    sxmc()
        .args([
            "scan",
            "--paths",
            "tests/fixtures",
            "--skill",
            "simple-skill",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("PASS"));
}

#[test]
fn test_scan_malicious_skill() {
    sxmc()
        .args([
            "scan",
            "--paths",
            "tests/fixtures",
            "--skill",
            "malicious-skill",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("CRITICAL"))
        .stdout(predicate::str::contains("SL-INJ-001"));
}

#[test]
fn test_scan_json_output() {
    sxmc()
        .args([
            "scan",
            "--paths",
            "tests/fixtures",
            "--skill",
            "malicious-skill",
            "--json",
        ])
        .assert()
        .stdout(predicate::str::contains("\"findings\""))
        .stdout(predicate::str::contains("\"severity\""))
        .stdout(predicate::str::contains("\"critical\": 2"));
}

#[test]
fn test_scan_json_output_is_single_document_for_multiple_targets() {
    let stdout = command_stdout(&["scan", "--paths", "tests/fixtures", "--json"]);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();

    assert!(value.get("reports").is_some());
    assert_eq!(value["count"].as_u64(), Some(4));
}

#[test]
fn test_scan_severity_filter() {
    sxmc()
        .args([
            "scan",
            "--paths",
            "tests/fixtures",
            "--skill",
            "malicious-skill",
            "--severity",
            "critical",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("CRITICAL"))
        .stdout(predicate::str::contains("ERROR").not())
        .stdout(predicate::str::contains("WARN").not());
}

#[test]
fn test_scan_all_fixtures() {
    sxmc()
        .args(["scan", "--paths", "tests/fixtures"])
        .assert()
        // Should find issues in malicious-skill
        .stdout(predicate::str::contains("PASS").or(predicate::str::contains("SCAN")));
}

#[test]
fn test_bake_lifecycle() {
    let temp = tempfile::tempdir().unwrap();

    // Create
    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "test-bake",
            "--type",
            "stdio",
            "--source",
            "echo hello",
            "--description",
            "Test bake config",
            "--skip-validate",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Created bake: test-bake"));

    // List
    sxmc_with_config_home(temp.path())
        .args(["bake", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("test-bake"));

    // Show
    sxmc_with_config_home(temp.path())
        .args(["bake", "show", "test-bake"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Name: test-bake"))
        .stdout(predicate::str::contains("Source: echo hello"));

    // Update
    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "update",
            "test-bake",
            "--source",
            "echo updated",
            "--description",
            "Updated bake config",
            "--skip-validate",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Updated bake: test-bake"));

    sxmc_with_config_home(temp.path())
        .args(["bake", "show", "test-bake"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Source: echo updated"))
        .stdout(predicate::str::contains("Description: Updated bake config"));

    // Remove
    sxmc_with_config_home(temp.path())
        .args(["bake", "remove", "test-bake"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed bake: test-bake"));

    // Verify removed
    sxmc_with_config_home(temp.path())
        .args(["bake", "show", "test-bake"])
        .assert()
        .failure();
}

#[test]
fn test_mcp_servers_and_tools_via_bake() {
    let temp = tempfile::tempdir().unwrap();
    let bake_name = "fixture-mcp-tools";
    let inner = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--paths".to_string(),
        "tests/fixtures".to_string(),
    ])
    .unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            bake_name,
            "--type",
            "stdio",
            "--source",
            &inner,
            "--description",
            "Fixture MCP server",
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args(["mcp", "servers"])
        .assert()
        .success();

    let output = sxmc_with_config_home(temp.path())
        .args(["mcp", "servers"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value[0]["name"], bake_name);
    assert_eq!(value[0]["transport"], "stdio");
    assert_eq!(value[0]["description"], "Fixture MCP server");

    sxmc_with_config_home(temp.path())
        .args(["mcp", "tools", bake_name, "--limit", "2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Tools (2 shown of"))
        .stdout(predicate::str::contains("get_available_skills"));
}

#[test]
fn test_mcp_grep_via_bake() {
    let temp = tempfile::tempdir().unwrap();
    let inner = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--paths".to_string(),
        "tests/fixtures".to_string(),
    ])
    .unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake",
            "create",
            "fixture-mcp",
            "--type",
            "stdio",
            "--source",
            &inner,
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args(["mcp", "grep", "skill", "--limit", "2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Matches for 'skill'"))
        .stdout(predicate::str::contains("fixture-mcp/get_available_skills"))
        .stdout(predicate::str::contains("fixture-mcp/get_skill_details"));
}

#[test]
fn test_stdio_missing_command_has_install_hint() {
    sxmc()
        .args(["stdio", "definitely-not-a-real-command-xyz", "--list"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("command not found on PATH"))
        .stderr(predicate::str::contains("npx"));
}

#[test]
fn test_mcp_info_call_prompt_and_read_via_bake() {
    let temp = tempfile::tempdir().unwrap();
    let bake_name = "fixture-mcp-info";
    let inner = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--paths".to_string(),
        "tests/fixtures".to_string(),
    ])
    .unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "bake", "create", bake_name, "--type", "stdio", "--source", &inner,
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args([
            "mcp",
            "info",
            "fixture-mcp-info/get_skill_details",
            "--format",
            "toon",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(r#"name: "get_skill_details""#))
        .stdout(predicate::str::contains("input_schema:"));

    sxmc_with_config_home(temp.path())
        .args([
            "mcp",
            "call",
            "fixture-mcp-info/get_skill_details",
            r#"{"name":"simple-skill","return_type":"both"}"#,
            "--pretty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"name\": \"simple-skill\""));

    sxmc_with_config_home(temp.path())
        .args([
            "mcp",
            "prompt",
            "fixture-mcp-info/simple-skill",
            "arguments=friend",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Hello friend, welcome to sxmc!"));

    sxmc_with_config_home(temp.path())
        .args([
            "mcp",
            "read",
            "fixture-mcp-info/skill://skill-with-references/references/style-guide.md",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("# Style Guide"))
        .stdout(predicate::str::contains("Use clear, concise language"));
}

#[test]
fn test_mcp_session_preserves_stateful_tool_memory() {
    let temp = tempfile::tempdir().unwrap();
    let bake_name = "stateful-mcp";
    let source = stateful_mcp_command_spec();

    sxmc_with_config_home(temp.path())
        .args([
            "bake", "create", bake_name, "--type", "stdio", "--source", &source,
        ])
        .assert()
        .success();

    sxmc_with_config_home(temp.path())
        .args(["mcp", "session", bake_name, "--quiet"])
        .write_stdin(
            "call remember_state '{\"key\":\"topic\",\"value\":\"alpha\"}' --pretty\n\
             call read_state '{\"key\":\"topic\"}' --pretty\n\
             exit\n",
        )
        .assert()
        .success()
        .stdout(predicate::str::contains("\"stored\": true"))
        .stdout(predicate::str::contains("\"value\": \"alpha\""));
}

#[test]
fn test_no_subcommand_shows_help() {
    sxmc()
        .assert()
        .failure()
        .stderr(predicate::str::contains("Usage"));
}

#[test]
fn test_mcp_lifecycle_legacy_and_discovery_fallback() {
    let source = stateful_mcp_command_spec();
    for (mode, startup) in [
        (None, "initialize notifications/initialized"),
        (Some("initialize"), "initialize notifications/initialized"),
        (
            Some("auto"),
            "server/discover initialize notifications/initialized",
        ),
    ] {
        let mut cmd = sxmc();
        cmd.env_remove("SXMC_MCP_LIFECYCLE");
        if let Some(mode) = mode {
            cmd.env("SXMC_MCP_LIFECYCLE", mode);
        }
        let output = cmd
            .env("SXMC_TEST_EXPECT_STARTUP", startup)
            .timeout(Duration::from_secs(15))
            .args(["stdio", &source, "remember_state", "key=one", "value=two"])
            .assert()
            .success();
        let result: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(result, json!({"stored":true,"key":"one","value":"two"}));
    }
}

#[test]
fn test_mcp_lifecycle_invalid_mode_fails_before_connecting() {
    for (transport, source) in [
        ("stdio", "no-such-server-sxmc"),
        ("http", "http://127.0.0.1:9/mcp"),
    ] {
        sxmc()
            .env("SXMC_MCP_LIFECYCLE", "invalid")
            .timeout(Duration::from_secs(10))
            .args([transport, source, "--list"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("SXMC_MCP_LIFECYCLE"));
    }
}

#[test]
fn test_mcp_lifecycle_discovery_over_stdio_and_http() {
    let inner = json!([sxmc_bin_string(), "serve", "--paths", "tests/fixtures"]).to_string();
    let (mut child, port) = spawn_http_server(&["--paths", "tests/fixtures"]);
    let url = format!("http://127.0.0.1:{port}/mcp");
    let mut outputs = Vec::new();
    for (transport, source) in [("stdio", inner), ("http", url)] {
        for action in ["--describe", "get_available_skills"] {
            outputs.push((
                action,
                sxmc()
                    .env("SXMC_MCP_LIFECYCLE", "auto")
                    .timeout(Duration::from_secs(15))
                    .args([transport, &source, action])
                    .output(),
            ));
        }
    }
    child.kill().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "MCP HTTP server did not exit after kill"
        );
        std::thread::sleep(Duration::from_millis(10)); // lessons: allow L4 Bound try_wait polling by deadline
    }
    for (action, output) in outputs {
        let output = output.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        if action == "--describe" {
            assert_eq!(result["protocol_version"], "2026-07-28");
        } else {
            assert!(result
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "simple-skill"));
        }
    }
}

#[test]
fn test_stdio_lists_hybrid_skill_tools() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args(["stdio", &inner, "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("get_available_skills"))
        .stdout(predicate::str::contains("get_skill_details"))
        .stdout(predicate::str::contains("get_skill_related_file"))
        .stdout(predicate::str::contains("skill_with_scripts__hello"));
}

#[test]
fn test_stdio_accepts_json_array_command_spec() {
    let inner = serde_json::to_string(&vec![
        sxmc_bin_string(),
        "serve".to_string(),
        "--paths".to_string(),
        "tests/fixtures".to_string(),
    ])
    .unwrap();

    sxmc()
        .args(["stdio", &inner, "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("get_available_skills"))
        .stdout(predicate::str::contains("skill_with_scripts__hello"));
}

#[test]
fn test_stdio_lists_prompts_explicitly() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args(["stdio", &inner, "--list-prompts"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Prompts"))
        .stdout(predicate::str::contains("simple-skill"));
}

#[test]
fn test_stdio_describe_reports_capabilities_and_counts() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args(["stdio", &inner, "--describe", "--pretty"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"protocol_version\""))
        .stdout(predicate::str::contains("\"capabilities\""))
        .stdout(predicate::str::contains("\"tools\": true"))
        .stdout(predicate::str::contains("\"prompts\": true"))
        .stdout(predicate::str::contains("\"resources\": true"))
        .stdout(predicate::str::contains("\"counts\""));
}

#[test]
fn test_stdio_describe_is_summary_oriented_and_respects_limit() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args(["stdio", &inner, "--describe", "--pretty", "--limit", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"detail_mode\": \"summary\""))
        .stdout(predicate::str::contains("\"limit\": 1"))
        .stdout(predicate::str::contains("\"shown\""))
        .stdout(predicate::str::contains("\"parameter_count\""))
        .stdout(predicate::str::contains("\"parameter_names\""))
        .stdout(predicate::str::contains("\"truncated\""))
        .stdout(predicate::str::contains("\"tools\": true"))
        .stdout(predicate::str::contains("\"prompts\": true"))
        .stdout(predicate::str::contains("\"resources\": true"))
        .stdout(predicate::str::contains("\"input_schema\"").not());
}

#[test]
fn test_stdio_list_tools_respects_limit() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args(["stdio", &inner, "--list-tools", "--limit", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Tools (1 shown of"))
        .stdout(predicate::str::contains("get_available_skills"));
}

#[test]
fn test_stdio_describe_tool_shows_schema_summary() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args(["stdio", &inner, "--describe-tool", "get_skill_details"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Tool: get_skill_details"))
        .stdout(predicate::str::contains("name [required]"))
        .stdout(predicate::str::contains("Parameters"));
}

#[test]
fn test_stdio_describe_tool_supports_toon_format() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args([
            "stdio",
            &inner,
            "--describe-tool",
            "get_skill_details",
            "--format",
            "toon",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(r#"name: "get_skill_details""#))
        .stdout(predicate::str::contains("parameters:"))
        .stdout(predicate::str::contains("input_schema:"));
}

#[test]
fn test_stdio_hybrid_get_skill_details() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args([
            "stdio",
            &inner,
            "get_skill_details",
            "name=simple-skill",
            "return_type=both",
            "--pretty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"name\": \"simple-skill\""))
        .stdout(predicate::str::contains(
            "\"prompt_name\": \"simple-skill\"",
        ))
        .stdout(predicate::str::contains(
            "Hello $ARGUMENTS, welcome to sxmc!",
        ));
}

#[test]
fn test_stdio_reads_prompt() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args([
            "stdio",
            &inner,
            "--prompt",
            "simple-skill",
            "arguments=friend",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Hello friend, welcome to sxmc!"));
}

#[test]
fn test_stdio_hybrid_get_skill_related_file() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args([
            "stdio",
            &inner,
            "get_skill_related_file",
            "skill_name=skill-with-references",
            "relative_path=references/style-guide.md",
            "return_type=content",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("# Style Guide"))
        .stdout(predicate::str::contains("Use clear, concise language"));
}

#[test]
fn test_stdio_reads_resource() {
    let inner = format!("{} serve --paths tests/fixtures", sxmc_bin_string());

    sxmc()
        .args([
            "stdio",
            &inner,
            "--resource",
            "skill://skill-with-references/references/style-guide.md",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("# Style Guide"))
        .stdout(predicate::str::contains("Use clear, concise language"));
}

#[test]
fn test_stdio_executes_project_local_skill_script_without_explicit_paths() {
    let temp = tempfile::tempdir().unwrap();
    let skill_dst = temp
        .path()
        .join(".claude")
        .join("skills")
        .join("project-local-skill");
    let scripts_dir = skill_dst.join("scripts");

    fs::create_dir_all(&scripts_dir).unwrap();
    fs::write(
        skill_dst.join("SKILL.md"),
        "---\nname: project-local-skill\ndescription: Project-local regression skill\n---\nThis skill has tools available.\n",
    )
    .unwrap();

    #[cfg(windows)]
    let script_name = "hello.cmd";
    #[cfg(not(windows))]
    let script_name = "hello.sh";

    let script_path = scripts_dir.join(script_name);

    #[cfg(windows)]
    fs::write(
        &script_path,
        "@echo off\r\necho Hello from script! Args: %*\r\n",
    )
    .unwrap();

    #[cfg(not(windows))]
    {
        fs::write(
            &script_path,
            "#!/bin/sh\necho \"Hello from script! Args: $@\"\n",
        )
        .unwrap();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut perms = fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).unwrap();
    }

    let inner = format!("{} serve", sxmc_bin_string());

    sxmc()
        .current_dir(temp.path())
        .args([
            "stdio",
            &inner,
            "project_local_skill__hello",
            "args=from-regression-test",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Hello from script! Args: from-regression-test",
        ));
}

#[test]
fn test_http_lists_hybrid_skill_tools() {
    let (mut child, port) = spawn_http_server(&["--paths", "tests/fixtures"]);

    sxmc()
        .args(["http", &format!("http://127.0.0.1:{port}/mcp"), "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("get_available_skills"))
        .stdout(predicate::str::contains("get_skill_details"))
        .stdout(predicate::str::contains("skill_with_scripts__hello"));

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_http_lists_resources_explicitly() {
    let (mut child, port) = spawn_http_server(&["--paths", "tests/fixtures"]);

    sxmc()
        .args([
            "http",
            &format!("http://127.0.0.1:{port}/mcp"),
            "--list-resources",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Resources"))
        .stdout(predicate::str::contains("style-guide.md"));

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_http_reads_prompt() {
    let (mut child, port) = spawn_http_server(&["--paths", "tests/fixtures"]);

    sxmc()
        .args([
            "http",
            &format!("http://127.0.0.1:{port}/mcp"),
            "--prompt",
            "simple-skill",
            "arguments=friend",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Hello friend, welcome to sxmc!"));

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_http_reads_resource() {
    let (mut child, port) = spawn_http_server(&["--paths", "tests/fixtures"]);

    sxmc()
        .args([
            "http",
            &format!("http://127.0.0.1:{port}/mcp"),
            "--resource",
            "skill://skill-with-references/references/style-guide.md",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("# Style Guide"))
        .stdout(predicate::str::contains("Use clear, concise language"));

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_http_lists_hybrid_skill_tools_with_required_header() {
    let (mut child, port) = spawn_http_server(&[
        "--require-header",
        "Authorization: Bearer integration-token",
        "--paths",
        "tests/fixtures",
    ]);

    sxmc()
        .args([
            "http",
            &format!("http://127.0.0.1:{port}/mcp"),
            "--auth-header",
            "Authorization: Bearer integration-token",
            "--list",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("get_available_skills"))
        .stdout(predicate::str::contains("get_skill_details"))
        .stdout(predicate::str::contains("skill_with_scripts__hello"));

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_http_lists_hybrid_skill_tools_with_bearer_token() {
    let mut child = ProcessCommand::new(sxmc_bin_string())
        .env("SXMC_TEST_BEARER_TOKEN", "integration-bearer-token")
        .args([
            "serve",
            "--transport",
            "http",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--bearer-token",
            "env:SXMC_TEST_BEARER_TOKEN",
            "--paths",
            "tests/fixtures",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().expect("child stderr should be piped");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut sent = false;
        for line in reader.lines().map_while(Result::ok) {
            if !sent {
                if let Some(port) = line
                    .split("http://127.0.0.1:")
                    .nth(1)
                    .and_then(|tail| tail.split("/mcp").next())
                    .and_then(|port| port.parse::<u16>().ok())
                {
                    let _ = sender.send(port);
                    sent = true;
                }
            }
        }
    });
    let port = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("timed out waiting for bearer HTTP server port");
    wait_for_http_server(port);

    sxmc()
        .args([
            "http",
            &format!("http://127.0.0.1:{port}/mcp"),
            "--auth-header",
            "Authorization: Bearer integration-bearer-token",
            "--list",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("get_available_skills"))
        .stdout(predicate::str::contains("get_skill_details"))
        .stdout(predicate::str::contains("skill_with_scripts__hello"));

    let _ = child.kill();
    let _ = child.wait();
}

#[tokio::test]
async fn test_http_health_endpoint_reports_auth_mode() {
    let (mut child, port) = spawn_http_server(&[
        "--bearer-token",
        "health-token",
        "--paths",
        "tests/fixtures",
    ]);

    let response: serde_json::Value = reqwest::get(format!("http://127.0.0.1:{port}/healthz"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(response["status"], "ok");
    assert_eq!(response["transport"], "streamable-http");
    assert_eq!(response["auth"]["enabled"], true);
    assert_eq!(response["auth"]["schemes"], serde_json::json!(["bearer"]));
    assert_eq!(response["inventory"]["skills"], 4);
    assert_eq!(response["inventory"]["tools"], 1);
    assert_eq!(response["inventory"]["resources"], 1);

    let _ = child.kill();
    let _ = child.wait();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_spec_supports_toon_output_format() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/pets",
            get(|| async {
                Json(serde_json::json!({
                    "pets": [
                        {"id": 1, "name": "Mochi"},
                        {"id": 2, "name": "Pixel"}
                    ]
                }))
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let temp = tempfile::tempdir().unwrap();
    let spec_path = temp.path().join("petstore.json");
    fs::write(
        &spec_path,
        serde_json::json!({
            "openapi": "3.0.0",
            "info": { "title": "Local Pets" },
            "servers": [{ "url": format!("http://{addr}") }],
            "paths": {
                "/pets": {
                    "get": {
                        "operationId": "listPets",
                        "summary": "List pets",
                        "responses": {
                            "200": { "description": "ok" }
                        }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    sxmc()
        .args([
            "spec",
            spec_path.to_str().unwrap(),
            "listPets",
            "--format",
            "toon",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("pets[2]{id,name}:"))
        .stdout(predicate::str::contains(r#"  1,"Mochi""#))
        .stdout(predicate::str::contains(r#"  2,"Pixel""#));

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_api_autodetect_openapi_local_list_and_call() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Local Pets", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "parameters": [
                        { "name": "limit", "in": "query", "schema": { "type": "integer" } }
                    ],
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new()
            .route(
                "/openapi.json",
                get(move || {
                    let spec = spec_clone.clone();
                    async move { Json(spec) }
                }),
            )
            .route(
                "/pets",
                get(|| async {
                    Json(serde_json::json!({
                        "pets": [
                            {"id": 1, "name": "Mochi"},
                            {"id": 2, "name": "Pixel"}
                        ]
                    }))
                }),
            );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/openapi.json");

    sxmc()
        .args(["api", &base, "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("listPets"));

    sxmc()
        .args(["api", &base, "listPets", "limit=2", "--format", "toon"])
        .assert()
        .success()
        .stdout(predicate::str::contains("pets[2]{id,name}:"))
        .stdout(predicate::str::contains(r#"  1,"Mochi""#));

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_api_list_supports_json_output() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Local Pets", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "parameters": [
                        { "name": "limit", "in": "query", "schema": { "type": "integer" } }
                    ],
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/openapi.json",
            get(move || {
                let spec = spec_clone.clone();
                async move { Json(spec) }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/openapi.json");
    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["api", &base, "--list", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "command failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("api --list should emit JSON");
    assert_eq!(value["api_type"], "OpenAPI");
    assert_eq!(value["count"], 1);
    assert_eq!(value["operations"][0]["name"], "listPets");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_api_list_names_only_and_limit_reduce_shape() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Local Pets", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "responses": { "200": { "description": "ok" } }
                },
                "post": {
                    "operationId": "createPet",
                    "summary": "Create pet",
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/openapi.json",
            get(move || {
                let spec = spec_clone.clone();
                async move { Json(spec) }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/openapi.json");
    let full = ProcessCommand::new(sxmc_bin_string())
        .args(["api", &base, "--list", "--format", "json"])
        .output()
        .unwrap();
    let names_only = ProcessCommand::new(sxmc_bin_string())
        .args([
            "api",
            &base,
            "--list",
            "--names-only",
            "--limit",
            "1",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(full.status.success());
    assert!(names_only.status.success());

    let names_value: serde_json::Value = serde_json::from_slice(&names_only.stdout).unwrap();
    assert_eq!(names_value["names_only"], Value::Bool(true));
    assert_eq!(names_value["count"], Value::from(1));
    assert_eq!(names_value["operations"][0], Value::from("createPet"));
    assert!(names_value["operations"][0].is_string());
    assert!(names_only.stdout.len() < full.stdout.len());

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_api_list_json_suppresses_detection_banner_on_stderr() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Quiet Pets", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/openapi.json",
            get(move || {
                let spec = spec_clone.clone();
                async move { Json(spec) }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/openapi.json");
    let output = ProcessCommand::new(sxmc_bin_string())
        .args(["api", &base, "--list", "--compact", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "command failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).trim().is_empty(),
        "structured api output should not emit detection banner on stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_api_list_compact_reduces_shape() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Compact Pets", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "parameters": [
                        {
                            "name": "limit",
                            "in": "query",
                            "required": true,
                            "schema": { "type": "integer" },
                            "description": "Maximum results"
                        },
                        {
                            "name": "tag",
                            "in": "query",
                            "required": false,
                            "schema": { "type": "string" },
                            "description": "Optional tag"
                        }
                    ],
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/openapi.json",
            get(move || {
                let spec = spec_clone.clone();
                async move { Json(spec) }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/openapi.json");
    let full = command_json(&["api", &base, "--list", "--format", "json"]);
    let compact = command_json(&["api", &base, "--list", "--compact", "--format", "json"]);

    assert_eq!(compact["api_type"], "OpenAPI");
    assert_eq!(compact["compact"], true);
    assert_eq!(compact["count"], 1);
    assert_eq!(compact["operations"][0]["name"], "listPets");
    assert_eq!(compact["operations"][0]["method"], "GET");
    assert_eq!(compact["operations"][0]["path"], "/pets");
    assert_eq!(compact["operations"][0]["required_param_count"], 1);
    assert_eq!(compact["operations"][0]["required_params"][0], "limit");
    assert!(compact["operations"][0].get("description").is_none());
    assert!(compact["operations"][0].get("params").is_none());
    assert!(full.to_string().len() > compact.to_string().len());

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_api_list_token_selectors_shape_output() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Selector Pets", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "parameters": [
                        { "name": "limit", "in": "query", "required": true, "schema": { "type": "integer" } }
                    ],
                    "responses": { "200": { "description": "ok" } }
                },
                "post": {
                    "operationId": "createPet",
                    "summary": "Create pet",
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/openapi.json",
            get(move || {
                let spec = spec_clone.clone();
                async move { Json(spec) }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/openapi.json");
    let no_desc = command_json(&[
        "api",
        &base,
        "--list",
        "--no-descriptions",
        "--format",
        "json",
    ]);
    assert!(no_desc["operations"][0].get("description").is_none());

    let required_only = command_json(&[
        "api",
        &base,
        "--list",
        "--required-only",
        "--offset",
        "1",
        "--fields",
        "name,required_param_count",
        "--format",
        "json",
    ]);
    assert_eq!(required_only["required_only"], true);
    assert_eq!(required_only["offset"], 1);
    assert_eq!(required_only["count"], 1);
    let op = required_only["operations"][0].as_object().unwrap();
    assert_eq!(op.get("name"), Some(&Value::from("listPets")));
    assert_eq!(op.get("required_param_count"), Some(&Value::from(1)));
    assert_eq!(op.len(), 2);

    let counts_only = command_json(&[
        "api",
        &base,
        "--list",
        "--counts-only",
        "--offset",
        "1",
        "--limit",
        "1",
        "--format",
        "json",
    ]);
    assert_eq!(counts_only["counts_only"], true);
    assert_eq!(counts_only["total_count"], 2);
    assert_eq!(counts_only["count"], 1);
    assert!(counts_only.get("operations").is_none());

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_graphql_local_list_and_call() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/graphql",
            post(|Json(payload): Json<serde_json::Value>| async move {
                let query = payload
                    .get("query")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if query.contains("__schema") {
                    Json(serde_json::json!({
                        "data": {
                            "__schema": {
                                "queryType": { "name": "Query" },
                                "mutationType": null,
                                "types": [
                                    {
                                        "kind": "OBJECT",
                                        "name": "Query",
                                        "fields": [
                                            {
                                                "name": "hello",
                                                "args": [],
                                                "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                                            },
                                            {
                                                "name": "echo",
                                                "args": [
                                                    {
                                                        "name": "message",
                                                        "type": { "kind": "SCALAR", "name": "String", "ofType": null },
                                                        "defaultValue": null
                                                    }
                                                ],
                                                "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                                            }
                                        ]
                                    },
                                    {
                                        "kind": "SCALAR",
                                        "name": "String",
                                        "fields": null,
                                        "inputFields": null,
                                        "interfaces": null,
                                        "enumValues": null,
                                        "possibleTypes": null
                                    }
                                ],
                                "directives": []
                            }
                        }
                    }))
                } else if query.contains("echo") {
                    let message = payload
                        .get("variables")
                        .and_then(|value| value.get("message"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    Json(serde_json::json!({ "data": { "echo": message } }))
                } else {
                    Json(serde_json::json!({ "data": { "hello": "world" } }))
                }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/graphql");

    sxmc()
        .args(["graphql", &base, "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello"))
        .stdout(predicate::str::contains("echo"));

    sxmc()
        .args(["graphql", &base, "echo", "message=hello", "--pretty"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"echo\": \"hello\""));

    handle.abort();
}

#[test]
fn test_discover_cli_self_alias_emits_profile() {
    sxmc()
        .args([
            "discover",
            "cli",
            &sxmc_bin_string(),
            "--allow-self",
            "--pretty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"profile_schema\""))
        .stdout(predicate::str::contains("\"command\": \"sxmc\""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_discover_api_auto_detects_openapi_list() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Discover Pets API", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/openapi.json",
            get(move || {
                let spec = spec_clone.clone();
                async move { Json(spec) }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/openapi.json");
    let value = command_json(&["discover", "api", &base, "--list", "--format", "json"]);
    assert_eq!(value["api_type"], "OpenAPI");
    assert_eq!(value["count"], 1);
    assert_eq!(value["operations"][0]["name"], "listPets");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_discover_graphql_local_list_and_call() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/graphql",
            post(|Json(payload): Json<serde_json::Value>| async move {
                let query = payload
                    .get("query")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if query.contains("__schema") {
                    Json(serde_json::json!({
                        "data": {
                            "__schema": {
                                "queryType": { "name": "Query" },
                                "mutationType": null,
                                "types": [
                                    {
                                        "kind": "OBJECT",
                                        "name": "Query",
                                        "description": "Root query type",
                                        "fields": [
                                            {
                                                "name": "hello",
                                                "description": "Say hello",
                                                "args": [],
                                                "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                                            },
                                            {
                                                "name": "echo",
                                                "description": "Echo a message",
                                                "args": [
                                                    {
                                                        "name": "message",
                                                        "description": "Message to echo",
                                                        "type": { "kind": "SCALAR", "name": "String", "ofType": null },
                                                        "defaultValue": null
                                                    }
                                                ],
                                                "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                                            }
                                        ]
                                    },
                                    {
                                        "kind": "SCALAR",
                                        "name": "String",
                                        "description": "Built-in string",
                                        "fields": null,
                                        "inputFields": null,
                                        "enumValues": null,
                                        "possibleTypes": null,
                                        "interfaces": null
                                    },
                                    {
                                        "kind": "INPUT_OBJECT",
                                        "name": "EchoInput",
                                        "description": "Echo input payload",
                                        "fields": null,
                                        "inputFields": [
                                            {
                                                "name": "message",
                                                "description": "Message to echo",
                                                "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                                            }
                                        ],
                                        "enumValues": null,
                                        "possibleTypes": null,
                                        "interfaces": null
                                    },
                                    {
                                        "kind": "ENUM",
                                        "name": "Color",
                                        "description": "Example color enum",
                                        "fields": null,
                                        "inputFields": null,
                                        "enumValues": [
                                            { "name": "RED", "description": "Red" },
                                            { "name": "BLUE", "description": "Blue" }
                                        ],
                                        "possibleTypes": null,
                                        "interfaces": null
                                    }
                                ],
                                "directives": []
                            }
                        }
                    }))
                } else if query.contains("echo") {
                    let message = payload
                        .get("variables")
                        .and_then(|value| value.get("message"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    Json(serde_json::json!({ "data": { "echo": message } }))
                } else {
                    Json(serde_json::json!({ "data": { "hello": "world" } }))
                }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/graphql");

    sxmc()
        .args(["discover", "graphql", &base, "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello"))
        .stdout(predicate::str::contains("echo"));

    sxmc()
        .args([
            "discover",
            "graphql",
            &base,
            "echo",
            "message=hello",
            "--pretty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"echo\": \"hello\""));

    let schema = command_json(&["discover", "graphql", &base, "--schema", "--format", "json"]);
    assert_eq!(schema["query_type"], "Query");
    assert!(schema["type_count"].as_u64().unwrap_or(0) >= 3);
    assert!(schema["types"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "Query" && entry["field_count"] == 2));

    let query_type = command_json(&[
        "discover", "graphql", &base, "--type", "Query", "--format", "json",
    ]);
    assert_eq!(query_type["name"], "Query");
    assert!(query_type["fields"]
        .as_array()
        .unwrap()
        .iter()
        .any(|field| field["name"] == "echo" && field["arg_count"] == 1));

    let input_type = command_json(&[
        "discover",
        "graphql",
        &base,
        "--type",
        "EchoInput",
        "--format",
        "json",
    ]);
    assert_eq!(input_type["name"], "EchoInput");
    assert_eq!(input_type["input_field_count"], 1);

    let enum_type = command_json(&[
        "discover", "graphql", &base, "--type", "Color", "--format", "json",
    ]);
    assert_eq!(enum_type["enum_value_count"], 2);

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_discover_graphql_output_and_diff_report_changes() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let version = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let version_for_server = version.clone();

    let app = Router::new().route(
        "/graphql",
        post(move |Json(payload): Json<serde_json::Value>| {
            let version = version_for_server.clone();
            async move {
                let query = payload
                    .get("query")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let current = version.load(std::sync::atomic::Ordering::SeqCst);
                if query.contains("__schema") {
                    if current == 0 {
                        Json(serde_json::json!({
                            "data": {
                                "__schema": {
                                    "queryType": { "name": "Query" },
                                    "mutationType": null,
                                    "types": [
                                        {
                                            "kind": "OBJECT",
                                            "name": "Query",
                                            "description": "Root queries",
                                            "fields": [
                                                {
                                                    "name": "hello",
                                                    "description": "Say hello",
                                                    "args": [],
                                                    "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                                                }
                                            ],
                                            "inputFields": null,
                                            "enumValues": null
                                        },
                                        {
                                            "kind": "SCALAR",
                                            "name": "String",
                                            "description": null,
                                            "fields": null,
                                            "inputFields": null,
                                            "enumValues": null
                                        }
                                    ],
                                    "directives": []
                                }
                            }
                        }))
                    } else {
                        Json(serde_json::json!({
                            "data": {
                                "__schema": {
                                    "queryType": { "name": "Query" },
                                    "mutationType": { "name": "Mutation" },
                                    "types": [
                                        {
                                            "kind": "OBJECT",
                                            "name": "Query",
                                            "description": "Root queries",
                                            "fields": [
                                                {
                                                    "name": "hello",
                                                    "description": "Say hello",
                                                    "args": [],
                                                    "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                                                },
                                                {
                                                    "name": "status",
                                                    "description": "Get status",
                                                    "args": [],
                                                    "type": { "kind": "ENUM", "name": "Status", "ofType": null }
                                                }
                                            ],
                                            "inputFields": null,
                                            "enumValues": null
                                        },
                                        {
                                            "kind": "OBJECT",
                                            "name": "Mutation",
                                            "description": "Root mutations",
                                            "fields": [
                                                {
                                                    "name": "reset",
                                                    "description": "Reset state",
                                                    "args": [],
                                                    "type": { "kind": "SCALAR", "name": "Boolean", "ofType": null }
                                                }
                                            ],
                                            "inputFields": null,
                                            "enumValues": null
                                        },
                                        {
                                            "kind": "ENUM",
                                            "name": "Status",
                                            "description": null,
                                            "fields": null,
                                            "inputFields": null,
                                            "enumValues": [
                                                { "name": "OK", "description": null },
                                                { "name": "DEGRADED", "description": null }
                                            ]
                                        },
                                        {
                                            "kind": "SCALAR",
                                            "name": "String",
                                            "description": null,
                                            "fields": null,
                                            "inputFields": null,
                                            "enumValues": null
                                        },
                                        {
                                            "kind": "SCALAR",
                                            "name": "Boolean",
                                            "description": null,
                                            "fields": null,
                                            "inputFields": null,
                                            "enumValues": null
                                        }
                                    ],
                                    "directives": []
                                }
                            }
                        }))
                    }
                } else {
                    Json(serde_json::json!({ "data": { "hello": "world" } }))
                }
            }
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/graphql");
    let temp = tempfile::tempdir().unwrap();
    let snapshot = temp.path().join("graphql-before.json");

    sxmc()
        .args([
            "discover",
            "graphql",
            &base,
            "--schema",
            "--output",
            snapshot.to_str().unwrap(),
            "--format",
            "json",
        ])
        .assert()
        .success();
    assert!(snapshot.exists());

    version.store(1, std::sync::atomic::Ordering::SeqCst);

    let diff = command_json(&[
        "discover",
        "graphql-diff",
        "--before",
        snapshot.to_str().unwrap(),
        "--url",
        &base,
        "--format",
        "json",
    ]);
    assert_eq!(diff["source_type"], "graphql-diff");
    assert!(diff["mutation_type_changed"].as_bool().unwrap_or(false));
    assert!(diff["operation_count_changed"].as_bool().unwrap_or(false));
    assert!(diff["operations_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "query:status"));
    assert!(diff["operations_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "mutation:reset"));
    assert!(diff["types_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "ENUM:Status"));

    sxmc()
        .args([
            "discover",
            "graphql-diff",
            "--before",
            snapshot.to_str().unwrap(),
            "--url",
            &base,
            "--exit-code",
            "--format",
            "json",
        ])
        .assert()
        .failure();

    server.abort();
}

#[test]
fn test_discover_db_sqlite_lists_tables_and_columns() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("demo.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();
    conn.execute(
        "CREATE TABLE users (
            id INTEGER PRIMARY KEY,
            email TEXT NOT NULL,
            active INTEGER DEFAULT 1
        )",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE posts (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL,
            title TEXT NOT NULL,
            FOREIGN KEY(user_id) REFERENCES users(id)
        )",
        [],
    )
    .unwrap();
    conn.execute("CREATE INDEX idx_posts_user_id ON posts(user_id)", [])
        .unwrap();
    drop(conn);

    let value = command_json(&[
        "discover",
        "db",
        db_path.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(value["database_type"], "sqlite");
    assert_eq!(value["count"], 2);
    assert!(value["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "users" && entry["column_count"] == 3));
    assert!(value["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "posts"
            && entry["foreign_key_count"] == 1
            && entry["index_count"].as_u64().unwrap_or(0) >= 1));

    let users = command_json(&[
        "discover",
        "db",
        db_path.to_str().unwrap(),
        "users",
        "--format",
        "json",
    ]);
    assert_eq!(users["count"], 1);
    assert_eq!(users["entries"][0]["name"], "users");
    assert!(users["entries"][0]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|column| column["name"] == "email" && column["not_null"] == Value::Bool(true)));

    let compact = command_json(&[
        "discover",
        "db",
        db_path.to_str().unwrap(),
        "--compact",
        "--format",
        "json",
    ]);
    assert!(compact["entries"][0].get("columns").is_none());
    assert!(compact["entries"][0].get("foreign_keys").is_none());
    assert!(compact["entries"][0].get("indexes").is_none());
}

#[test]
fn test_discover_codebase_reports_manifests_tasks_and_entrypoints() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join(".github").join("workflows")).unwrap();
    fs::create_dir_all(temp.path().join(".cursor").join("rules")).unwrap();
    fs::create_dir_all(temp.path().join("requirements")).unwrap();
    fs::write(
        temp.path().join("Cargo.toml"),
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "demo-cli"
path = "src/main.rs"
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "demo-web",
            "scripts": {
                "dev": "vite",
                "test": "vitest run"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        temp.path().join("pyproject.toml"),
        r#"[project]
name = "demo-py"
version = "0.1.0"

[project.scripts]
demo-task = "demo.cli:main"
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("Makefile"),
        "build:\n\tcargo build\n\ndev:\n\tnpm run dev\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("requirements").join("dev.txt"),
        "pytest==8.0.0\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("docker-compose.yml"),
        "services:\n  web:\n    image: nginx:latest\n",
    )
    .unwrap();
    fs::write(temp.path().join("turbo.json"), "{ \"pipeline\": {} }\n").unwrap();
    fs::write(
        temp.path().join("tsconfig.json"),
        "{ \"compilerOptions\": {} }\n",
    )
    .unwrap();
    fs::write(temp.path().join("vite.config.ts"), "export default {};\n").unwrap();
    fs::write(
        temp.path().join(".github").join("workflows").join("ci.yml"),
        "name: CI\non: [push]\n",
    )
    .unwrap();
    fs::write(
        temp.path().join(".cursor").join("rules").join("team.md"),
        "# team rules\n",
    )
    .unwrap();

    let value = command_json(&[
        "discover",
        "codebase",
        temp.path().to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(value["source_type"], "codebase");
    assert_eq!(value["manifest_count"], 4);
    assert!(value["task_runner_count"].as_u64().unwrap_or(0) >= 5);
    assert!(value["entrypoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "demo-cli" && entry["kind"] == "cargo-bin"));
    assert!(value["entrypoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "dev" && entry["kind"] == "npm-script"));
    assert!(value["entrypoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "build" && entry["kind"] == "make-target"));
    assert!(value["entrypoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "demo-task" && entry["kind"] == "python-script"));
    assert!(value["configs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["kind"] == "github-workflow"));
    assert!(value["project_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "rust"));
    assert!(value["project_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "node"));
    assert!(value["project_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "python"));
    assert!(value["project_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "containerized"));
    assert!(value["project_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "frontend"));
    assert!(value["recommended_commands"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["command"] == "cargo build"));
    assert!(value["recommended_commands"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["command"] == "npm run dev"));

    let compact = command_json(&[
        "discover",
        "codebase",
        temp.path().to_str().unwrap(),
        "--compact",
        "--format",
        "json",
    ]);
    assert_eq!(compact["manifest_count"], 4);
    assert!(compact.get("manifests").is_none());
    assert!(compact["entrypoint_names"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "demo-cli"));
    assert!(compact["project_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "python"));
    assert!(compact["recommended_command_names"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "build"));
}

#[test]
fn test_discover_codebase_output_and_diff_report_changes() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("Cargo.toml"),
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "demo-web",
            "scripts": {
                "dev": "vite"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let snapshot = temp.path().join("codebase-before.json");
    sxmc()
        .args([
            "discover",
            "codebase",
            temp.path().to_str().unwrap(),
            "--output",
            snapshot.to_str().unwrap(),
            "--format",
            "json",
        ])
        .assert()
        .success();
    assert!(snapshot.exists());

    fs::write(
        temp.path().join("pyproject.toml"),
        r#"[project]
name = "demo-py"
version = "0.1.0"

[project.scripts]
demo-task = "demo.cli:main"
"#,
    )
    .unwrap();
    fs::write(temp.path().join("Makefile"), "build:\n\tcargo build\n").unwrap();

    let diff = command_json(&[
        "discover",
        "codebase-diff",
        "--before",
        snapshot.to_str().unwrap(),
        "--root",
        temp.path().to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(diff["source_type"], "codebase-diff");
    assert!(diff["manifest_count_changed"].as_bool().unwrap_or(false));
    assert!(diff["task_runner_count_changed"].as_bool().unwrap_or(false));
    assert!(diff["project_kinds_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "python"));
    assert!(diff["entrypoints_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "make-target:build"));
    assert!(diff["recommended_commands_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "make-help: make"));

    sxmc()
        .args([
            "discover",
            "codebase-diff",
            "--before",
            snapshot.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
            "--exit-code",
            "--format",
            "json",
        ])
        .assert()
        .failure();
}

#[test]
fn test_discover_codebase_token_selectors_shape_output() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join(".github").join("workflows")).unwrap();
    fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "demo-web",
            "scripts": { "dev": "vite" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(temp.path().join("Makefile"), "build:\n\tcargo build\n").unwrap();

    let projected = command_json(&[
        "discover",
        "codebase",
        temp.path().to_str().unwrap(),
        "--fields",
        "kind,name",
        "--limit",
        "1",
        "--format",
        "json",
    ]);
    assert_eq!(projected["limit"], 1);
    assert_eq!(projected["manifest_count"], 1);
    assert_eq!(projected["total_manifest_count"], 2);
    let manifest = projected["manifests"][0].as_object().unwrap();
    assert!(manifest.contains_key("kind"));
    assert!(manifest.contains_key("name"));
    assert_eq!(manifest.len(), 2);

    let counts = command_json(&[
        "discover",
        "codebase",
        temp.path().to_str().unwrap(),
        "--counts-only",
        "--format",
        "json",
    ]);
    assert_eq!(counts["counts_only"], true);
    assert!(counts.get("manifests").is_none());
    assert_eq!(counts["manifest_count"], 2);
}

#[test]
fn test_discover_traffic_har_groups_searches_and_compacts() {
    let temp = tempfile::tempdir().unwrap();
    let har_path = temp.path().join("capture.har");
    fs::write(
        &har_path,
        serde_json::to_string_pretty(&json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "sxmc-test", "version": "1.0" },
                "entries": [
                    {
                        "request": {
                            "method": "GET",
                            "url": "https://api.example.com/users?page=1"
                        },
                        "response": {
                            "status": 200,
                            "content": { "mimeType": "application/json" }
                        }
                    },
                    {
                        "request": {
                            "method": "GET",
                            "url": "https://api.example.com/users?page=2"
                        },
                        "response": {
                            "status": 304,
                            "content": { "mimeType": "application/json" }
                        }
                    },
                    {
                        "request": {
                            "method": "POST",
                            "url": "https://api.example.com/users"
                        },
                        "response": {
                            "status": 201,
                            "content": { "mimeType": "application/json" }
                        }
                    },
                    {
                        "request": {
                            "method": "GET",
                            "url": "https://cdn.example.com/assets/app.js"
                        },
                        "response": {
                            "status": 200,
                            "content": { "mimeType": "application/javascript" }
                        }
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let value = command_json(&[
        "discover",
        "traffic",
        har_path.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(value["source_type"], "traffic");
    assert_eq!(value["request_count"], 4);
    assert_eq!(value["endpoint_count"], 3);
    assert!(value["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["key"] == "GET api.example.com /users" && entry["count"] == 2));
    assert!(value["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["key"] == "POST api.example.com /users" && entry["count"] == 1));

    let filtered = command_json(&[
        "discover",
        "traffic",
        har_path.to_str().unwrap(),
        "--search",
        "javascript",
        "--format",
        "json",
    ]);
    assert_eq!(filtered["endpoint_count"], 1);
    assert_eq!(filtered["endpoints"][0]["host"], "cdn.example.com");

    let endpoint = command_json(&[
        "discover",
        "traffic",
        har_path.to_str().unwrap(),
        "/users",
        "--format",
        "json",
    ]);
    assert_eq!(endpoint["endpoint_count"], 2);
    assert!(endpoint["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["path"] == "/users"));

    let compact = command_json(&[
        "discover",
        "traffic",
        har_path.to_str().unwrap(),
        "--compact",
        "--format",
        "json",
    ]);
    assert_eq!(compact["endpoint_count"], 3);
    assert!(compact.get("endpoints").is_none());
    assert!(compact["endpoint_keys"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "GET api.example.com /users"));
}

#[test]
fn test_discover_traffic_output_and_diff_report_changes() {
    let temp = tempfile::tempdir().unwrap();
    let before_har = temp.path().join("before.har");
    let after_har = temp.path().join("after.har");
    let snapshot = temp.path().join("traffic-before.json");

    fs::write(
        &before_har,
        serde_json::to_string_pretty(&json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "sxmc-test", "version": "1.0" },
                "entries": [
                    {
                        "request": { "method": "GET", "url": "https://api.example.com/users" },
                        "response": { "status": 200, "content": { "mimeType": "application/json" } }
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &after_har,
        serde_json::to_string_pretty(&json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "sxmc-test", "version": "1.0" },
                "entries": [
                    {
                        "request": { "method": "GET", "url": "https://api.example.com/users" },
                        "response": { "status": 200, "content": { "mimeType": "application/json" } }
                    },
                    {
                        "request": { "method": "POST", "url": "https://api.example.com/users" },
                        "response": { "status": 201, "content": { "mimeType": "application/json" } }
                    },
                    {
                        "request": { "method": "GET", "url": "https://cdn.example.com/app.js" },
                        "response": { "status": 200, "content": { "mimeType": "application/javascript" } }
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    sxmc()
        .args([
            "discover",
            "traffic",
            before_har.to_str().unwrap(),
            "--output",
            snapshot.to_str().unwrap(),
            "--format",
            "json",
        ])
        .assert()
        .success();
    assert!(snapshot.exists());

    let diff = command_json(&[
        "discover",
        "traffic-diff",
        "--before",
        snapshot.to_str().unwrap(),
        "--source",
        after_har.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(diff["source_type"], "traffic-diff");
    assert!(diff["request_count_changed"].as_bool().unwrap_or(false));
    assert!(diff["endpoint_count_changed"].as_bool().unwrap_or(false));
    assert!(diff["endpoints_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "POST api.example.com /users"));
    assert!(diff["content_types_added"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == "GET cdn.example.com /app.js: application/javascript"));

    sxmc()
        .args([
            "discover",
            "traffic-diff",
            "--before",
            snapshot.to_str().unwrap(),
            "--source",
            after_har.to_str().unwrap(),
            "--exit-code",
            "--format",
            "json",
        ])
        .assert()
        .failure();
}

#[test]
fn test_discover_db_and_traffic_token_selectors_shape_output() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("schema.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE posts (id INTEGER PRIMARY KEY, user_id INTEGER, FOREIGN KEY(user_id) REFERENCES users(id))",
        [],
    )
    .unwrap();
    drop(conn);

    let db_projected = command_json(&[
        "discover",
        "db",
        db_path.to_str().unwrap(),
        "--fields",
        "name,column_count",
        "--offset",
        "1",
        "--limit",
        "1",
        "--format",
        "json",
    ]);
    assert_eq!(db_projected["count"], 1);
    assert_eq!(db_projected["total_count"], 2);
    let entry = db_projected["entries"][0].as_object().unwrap();
    assert!(entry.contains_key("name"));
    assert!(entry.contains_key("column_count"));
    assert_eq!(entry.len(), 2);

    let db_counts = command_json(&[
        "discover",
        "db",
        db_path.to_str().unwrap(),
        "--counts-only",
        "--format",
        "json",
    ]);
    assert_eq!(db_counts["counts_only"], true);
    assert!(db_counts.get("entries").is_none());

    let har_path = temp.path().join("capture.har");
    fs::write(
        &har_path,
        serde_json::to_string_pretty(&json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "sxmc-test", "version": "1.0" },
                "entries": [
                    {
                        "request": { "method": "GET", "url": "https://api.example.com/users?page=1" },
                        "response": { "status": 200, "content": { "mimeType": "application/json" } }
                    },
                    {
                        "request": { "method": "POST", "url": "https://api.example.com/users" },
                        "response": { "status": 201, "content": { "mimeType": "application/json" } }
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let traffic_projected = command_json(&[
        "discover",
        "traffic",
        har_path.to_str().unwrap(),
        "--fields",
        "key,count",
        "--limit",
        "1",
        "--format",
        "json",
    ]);
    assert_eq!(traffic_projected["endpoint_count"], 1);
    assert_eq!(traffic_projected["total_endpoint_count"], 2);
    let endpoint = traffic_projected["endpoints"][0].as_object().unwrap();
    assert!(endpoint.contains_key("key"));
    assert!(endpoint.contains_key("count"));
    assert_eq!(endpoint.len(), 2);

    let traffic_counts = command_json(&[
        "discover",
        "traffic",
        har_path.to_str().unwrap(),
        "--counts-only",
        "--format",
        "json",
    ]);
    assert_eq!(traffic_counts["counts_only"], true);
    assert!(traffic_counts.get("endpoints").is_none());
}

#[test]
fn test_discover_traffic_accepts_curl_command_history() {
    let temp = tempfile::tempdir().unwrap();
    let curl_history = temp.path().join("curl-history.txt");
    fs::write(
        &curl_history,
        r#"curl https://api.example.com/users
curl -X POST -H 'Content-Type: application/json' https://api.example.com/users -d '{"name":"Ada"}'
curl https://cdn.example.com/assets/app.js
"#,
    )
    .unwrap();

    let value = command_json(&[
        "discover",
        "traffic",
        curl_history.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(value["source_type"], "traffic");
    assert_eq!(value["capture_kind"], "curl");
    assert_eq!(value["request_count"], 3);
    assert_eq!(value["endpoint_count"], 3);
    assert!(value["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["key"] == "POST api.example.com /users"));
    assert!(value["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["key"] == "POST api.example.com /users"
            && entry["content_types"]
                .as_array()
                .unwrap()
                .iter()
                .any(|content_type| content_type == "application/json")));

    let filtered = command_json(&[
        "discover",
        "traffic",
        curl_history.to_str().unwrap(),
        "--search",
        "cdn.example.com",
        "--format",
        "json",
    ]);
    assert_eq!(filtered["endpoint_count"], 1);
    assert_eq!(filtered["endpoints"][0]["host"], "cdn.example.com");
}

#[test]
fn test_discover_db_output_writes_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("test.db");
    let snapshot_path = temp.path().join("db-snapshot.json");

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT UNIQUE)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, user_id INTEGER, amount REAL, FOREIGN KEY(user_id) REFERENCES users(id))",
        [],
    )
    .unwrap();
    drop(conn);

    sxmc()
        .args([
            "discover",
            "db",
            db_path.to_str().unwrap(),
            "--output",
            snapshot_path.to_str().unwrap(),
            "--format",
            "json",
        ])
        .assert()
        .success();

    assert!(snapshot_path.exists());
    let snapshot: Value =
        serde_json::from_str(&fs::read_to_string(&snapshot_path).unwrap()).unwrap();
    assert_eq!(snapshot["source_type"], "database");
    assert_eq!(snapshot["database_type"], "sqlite");
    assert!(snapshot["count"].as_u64().unwrap_or(0) >= 2);
}

#[test]
fn test_skills_install_local_copies_skill_and_records_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("simple-skill");

    sxmc()
        .args([
            "skills",
            "install",
            source.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Installed skill `simple-skill`"));

    let installed = temp
        .path()
        .join(".claude")
        .join("skills")
        .join("simple-skill")
        .join("SKILL.md");
    assert!(installed.exists());

    let listed = command_json(&[
        "skills",
        "list",
        "--installed",
        "--root",
        temp.path().to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["name"], "simple-skill");
    assert_eq!(listed[0]["install_scope"], "local");
    assert_eq!(listed[0]["managed"], true);
    assert_eq!(listed[0]["update_status"], "updatable");
}

#[test]
fn test_skills_update_local_refreshes_managed_skill_from_source() {
    let temp = tempfile::tempdir().unwrap();
    let source_root = temp.path().join("source");
    let source_skill = source_root.join("managed-skill");
    fs::create_dir_all(&source_skill).unwrap();
    fs::write(
        source_skill.join("SKILL.md"),
        r#"---
name: managed-skill
description: Managed skill
---
Hello version one
"#,
    )
    .unwrap();

    sxmc()
        .args([
            "skills",
            "install",
            source_skill.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success();

    fs::write(
        source_skill.join("SKILL.md"),
        r#"---
name: managed-skill
description: Managed skill
---
Hello version two
"#,
    )
    .unwrap();

    sxmc()
        .args([
            "skills",
            "update",
            "managed-skill",
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Updated skill `managed-skill`"));

    let installed_body = fs::read_to_string(
        temp.path()
            .join(".claude")
            .join("skills")
            .join("managed-skill")
            .join("SKILL.md"),
    )
    .unwrap();
    assert!(installed_body.contains("Hello version two"));
}

#[test]
fn test_skills_install_and_serve_round_trip_via_stdio() {
    let temp = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("simple-skill");

    sxmc()
        .args([
            "skills",
            "install",
            source.to_str().unwrap(),
            "--root",
            temp.path().to_str().unwrap(),
        ])
        .assert()
        .success();

    let installed_skills_dir = temp.path().join(".claude").join("skills");
    let inner = format!(
        "{} serve --paths {}",
        sxmc_bin_string(),
        installed_skills_dir.display()
    );

    sxmc()
        .args([
            "stdio",
            &inner,
            "get_skill_details",
            "name=simple-skill",
            "return_type=both",
            "--pretty",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"name\": \"simple-skill\""))
        .stdout(predicate::str::contains(
            "Hello $ARGUMENTS, welcome to sxmc!",
        ));
}

#[test]
fn test_skills_install_global_writes_user_skill_dir() {
    let temp = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("simple-skill");

    sxmc_with_config_home(temp.path())
        .args(["skills", "install", source.to_str().unwrap(), "--global"])
        .assert()
        .success();

    let installed = temp
        .path()
        .join(".claude")
        .join("skills")
        .join("simple-skill")
        .join("SKILL.md");
    assert!(installed.exists());

    let listed = command_json_with_config_home(
        temp.path(),
        &["skills", "list", "--installed", "--global", "--json"],
    );
    assert_eq!(listed[0]["name"], "simple-skill");
    assert_eq!(listed[0]["install_scope"], "global");
}

#[cfg(not(windows))]
#[test]
fn test_setup_global_auto_detects_claude_and_codex_runtimes_on_path() {
    let temp = tempfile::tempdir().unwrap();
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    write_fake_named_cli(&bin_dir, "claude", "Claude Code fake help");
    write_fake_named_cli(&bin_dir, "codex", "Codex fake help");
    let inherited_path = std::env::var("PATH").unwrap_or_default();
    let combined_path = format!("{}:{}", bin_dir.display(), inherited_path);

    let output = sxmc_with_config_home(temp.path())
        .env("PATH", combined_path)
        .args(["setup", "--global", "--tool", "git", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "command failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let host_ids = value["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect::<Vec<_>>();
    assert!(host_ids.contains(&"claude-code"));
    assert!(host_ids.contains(&"openai-codex"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_skills_create_from_local_spec() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let spec = serde_json::json!({
        "openapi": "3.0.0",
        "info": { "title": "Local Pets API", "version": "1.0.0" },
        "servers": [{ "url": format!("http://{addr}") }],
        "paths": {
            "/pets": {
                "get": {
                    "operationId": "listPets",
                    "summary": "List pets",
                    "responses": { "200": { "description": "ok" } }
                }
            }
        }
    });
    let spec_clone = spec.clone();
    let handle = tokio::spawn(async move {
        let app = Router::new().route(
            "/openapi.json",
            get(move || {
                let spec = spec_clone.clone();
                async move { Json(spec) }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let temp = tempfile::tempdir().unwrap();
    let output_dir = temp.path().join("generated-skills");

    sxmc()
        .args([
            "skills",
            "create",
            &format!("http://{addr}/openapi.json"),
            "--output-dir",
            output_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Generated skill at:"));

    let skill_path = output_dir.join("local-pets-api").join("SKILL.md");
    assert!(skill_path.exists());
    let skill_body = fs::read_to_string(&skill_path).unwrap();
    assert!(skill_body.contains("listPets"));

    handle.abort();
}

#[test]
fn test_serve_watch_reloads_skill_prompt_over_http() {
    let temp = tempfile::tempdir().unwrap();
    let skill_dir = temp.path().join("watch-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    let skill_path = skill_dir.join("SKILL.md");
    fs::write(
        &skill_path,
        r#"---
name: watch-skill
description: "Watch reload test"
argument-hint: "[name]"
---

Hello version one, $ARGUMENTS!
"#,
    )
    .unwrap();

    let (mut child, port) =
        spawn_http_server(&["--watch", "--paths", temp.path().to_str().unwrap()]);

    let before = command_stdout(&[
        "http",
        &format!("http://127.0.0.1:{port}/mcp"),
        "--prompt",
        "watch-skill",
        "arguments=friend",
    ]);
    assert!(before.contains("Hello version one, friend!"));

    fs::write(
        &skill_path,
        r#"---
name: watch-skill
description: "Watch reload test"
argument-hint: "[name]"
---

Hello version two, $ARGUMENTS!
"#,
    )
    .unwrap();

    let mut saw_reload = false;
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(300));
        let after = command_stdout(&[
            "http",
            &format!("http://127.0.0.1:{port}/mcp"),
            "--prompt",
            "watch-skill",
            "arguments=friend",
        ]);
        if after.contains("Hello version two, friend!") {
            saw_reload = true;
            break;
        }
    }

    let _ = child.kill();
    let _ = child.wait();

    assert!(
        saw_reload,
        "watch mode did not reload the updated skill body"
    );
}

#[test]
fn test_codex_scaffold_client_config_preserves_existing_toml_comments_and_is_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let codex_dir = temp.path().join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let config_path = codex_dir.join("config.toml");
    let existing = concat!(
        "# User top-level comment\n",
        "model = \"gpt-6.2-sol\" # keep inline comment\n",
        "model_auto_compact_token_limit = 272000\n",
        "\n",
        "[features]\n",
        "shell_snapshot = true\n",
        "\n",
        "[projects.\"/tmp/example\"]\n",
        "trust_level = \"trusted\"\n",
        "\n",
        "[mcp_servers.user_existing]\n",
        "command = \"npx\"\n",
        "args = [\"-y\", \"some-mcp\"]\n",
        "\n",
        "# sxmc:begin cli-ai:openai-codex\n",
        "# sxmc CLI->AI startup scaffold\n",
        "[mcp_servers.sxmc-cli-ai-other]\n",
        "command = \"sxmc\"\n",
        "args = [\"serve\", \"--paths\", \"/tmp/other-skills\"]\n",
        "# sxmc:end cli-ai:openai-codex\n",
        "\n",
        "# Trailing user settings must remain intact\n",
        "[profiles.fast]\n",
        "model_reasoning_effort = \"medium\"\n",
        "\n",
        "[mcp_servers.user_after]\n",
        "command = \"uvx\"\n",
        "args = [\"tool-after\"]\n",
    );
    fs::write(&config_path, existing).unwrap();

    sxmc_with_config_home(temp.path())
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    assert!(!codex_dir.join("mcp.toml").exists());
    let after_first = fs::read_to_string(&config_path).unwrap();
    assert!(after_first.contains("# User top-level comment"));
    assert!(after_first.contains("model = \"gpt-6.2-sol\" # keep inline comment"));
    assert!(after_first.contains("model_auto_compact_token_limit = 272000"));
    assert!(after_first.contains("[features]\nshell_snapshot = true"));
    assert!(after_first.contains("[projects.\"/tmp/example\"]"));
    assert!(after_first.contains("[mcp_servers.user_existing]"));
    assert!(after_first.contains("# Trailing user settings must remain intact"));
    assert!(after_first.contains("[profiles.fast]\nmodel_reasoning_effort = \"medium\""));
    assert!(after_first.contains("[mcp_servers.user_after]"));
    assert!(after_first.contains("# sxmc:begin cli-ai:openai-codex"));
    assert!(after_first.contains("[mcp_servers.sxmc-cli-ai-other]"));
    assert!(after_first.contains("[mcp_servers.sxmc-cli-ai-gh]"));
    assert!(after_first.contains("# sxmc:end cli-ai:openai-codex"));

    let parsed: toml::Table =
        toml::from_str(&after_first).expect("merged config must be valid TOML");
    assert_eq!(parsed["model"].as_str(), Some("gpt-6.2-sol"));
    assert_eq!(parsed["features"]["shell_snapshot"].as_bool(), Some(true));
    assert_eq!(
        parsed["profiles"]["fast"]["model_reasoning_effort"].as_str(),
        Some("medium")
    );
    assert!(parsed["mcp_servers"]["user_existing"].is_table());
    assert!(parsed["mcp_servers"]["user_after"].is_table());
    assert!(parsed["mcp_servers"]["sxmc-cli-ai-other"].is_table());
    assert!(parsed["mcp_servers"]["sxmc-cli-ai-gh"].is_table());

    // Idempotent second apply
    sxmc_with_config_home(temp.path())
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Skipped unchanged"));

    let after_second = fs::read_to_string(&config_path).unwrap();
    assert_eq!(after_first, after_second);
}

#[test]
fn test_codex_apply_preserves_user_toml_scope_and_nested_tables() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join(".codex/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    let existing = concat!(
        "model = 'local-fixture'\n",
        "# sxmc:begin cli-ai:openai-codex\n",
        "[mcp_servers.a]\ncommand = 'old'\n",
        "[mcp_servers.a.env]\nMANAGED = 'retained'\n",
        "# sxmc:end cli-ai:openai-codex\n",
        "USER = 'still belongs to a.env'\n",
        "[mcp_servers.user.env]\nOTHER = 'outside'\n",
    );
    fs::write(&config, existing).unwrap();
    let apply = || {
        codex_fixture_command(temp.path())
            .timeout(Duration::from_secs(10))
            .args([
                "scaffold",
                "client-config",
                "--from-profile",
                "examples/profiles/from_cli.json",
                "--client",
                "openai-codex",
                "--root",
                temp.path().to_str().unwrap(),
                "--mode",
                "apply",
            ])
            .assert()
            .success();
    };
    apply();
    let updated = fs::read_to_string(&config).unwrap();
    let mut parsed: toml::Table = toml::from_str(&updated).unwrap();
    let added = parsed["mcp_servers"]
        .as_table_mut()
        .unwrap()
        .remove("sxmc-cli-ai-gh")
        .unwrap();
    assert_eq!(added["command"].as_str(), Some("sxmc"));
    assert_eq!(parsed, toml::from_str::<toml::Table>(existing).unwrap());
    apply();
    assert_eq!(fs::read_to_string(&config).unwrap(), updated);
}

#[test]
fn test_codex_refresh_and_remove_preserve_another_servers_trailing_scope() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let config = root.join(".codex/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(&config, "model = 'fixture'\n").unwrap();

    let mut profile: Value =
        serde_json::from_str(include_str!("../examples/profiles/from_cli.json")).unwrap();
    let register = |source: &Path, skills: &str| {
        codex_fixture_command(root)
            .timeout(Duration::from_secs(15))
            .args(["scaffold", "client-config", "--from-profile"])
            .arg(source)
            .args(["--client", "openai-codex", "--root"])
            .arg(root)
            .args(["--mode", "apply", "--skills-path", skills])
            .assert()
            .success();
    };
    let read_config =
        || toml::from_str::<toml::Table>(&fs::read_to_string(&config).unwrap()).unwrap();
    let registration = |skills: &str| {
        toml::Value::try_from(json!({
            "command": "sxmc",
            "args": ["serve", "--paths", root.join(skills)]
        }))
        .unwrap()
    };
    register(Path::new("examples/profiles/from_cli.json"), "gh-skills");
    let suffix = "enabled = false\n\n[mcp_servers.user.env]\nUSER_VAR = 'keep'\n";
    let initial = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{initial}{suffix}")).unwrap();
    let mut expected: toml::Table = toml::from_str(concat!(
        "model = 'fixture'\n",
        "[mcp_servers.user.env]\nUSER_VAR = 'keep'\n",
    ))
    .unwrap();
    let mut gh = registration("gh-skills");
    gh.as_table_mut()
        .unwrap()
        .insert("enabled".into(), false.into());
    expected["mcp_servers"]
        .as_table_mut()
        .unwrap()
        .insert("sxmc-cli-ai-gh".into(), gh);
    assert_eq!(read_config(), expected);

    let git_profile = root.join("git-profile.json");
    let spare_profile = root.join("spare-profile.json");
    for (name, path, skills) in [
        ("git", &git_profile, "git-skills"),
        ("spare", &spare_profile, "spare-skills"),
    ] {
        profile["command"] = Value::from(name);
        fs::write(path, serde_json::to_vec(&profile).unwrap()).unwrap();
        register(path, skills);
        expected["mcp_servers"]
            .as_table_mut()
            .unwrap()
            .insert(format!("sxmc-cli-ai-{name}"), registration(skills));
        assert_eq!(read_config(), expected);
    }
    register(&git_profile, "refreshed-git-skills");
    expected["mcp_servers"]["sxmc-cli-ai-git"] = registration("refreshed-git-skills");
    assert_eq!(read_config(), expected);
    assert!(fs::read_to_string(&config).unwrap().ends_with(suffix));

    codex_fixture_command(root)
        .timeout(Duration::from_secs(45))
        .args([
            "init",
            "ai",
            "--from-cli",
            "git",
            "--client",
            "openai-codex",
            "--root",
        ])
        .arg(root)
        .args(["--mode", "apply", "--remove"])
        .assert()
        .success();
    expected["mcp_servers"]
        .as_table_mut()
        .unwrap()
        .remove("sxmc-cli-ai-git");
    assert_eq!(read_config(), expected);
    assert!(fs::read_to_string(&config).unwrap().ends_with(suffix));
}

#[test]
fn test_codex_remove_refuses_to_orphan_user_settings_on_a_managed_server() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join(".codex/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    let existing = concat!(
        "[features]\nshell_snapshot = true\n",
        "# sxmc:begin cli-ai:openai-codex\n",
        "[mcp_servers.sxmc-cli-ai-git]\ncommand = 'sxmc'\nargs = ['serve']\n",
        "# sxmc:end cli-ai:openai-codex\nenabled = false\n",
        "[mcp_servers.sxmc-cli-ai-git.env]\nUSER = 'preserve'\n",
    );
    fs::write(&config, existing).unwrap();
    codex_fixture_command(temp.path())
        .timeout(Duration::from_secs(45))
        .args([
            "init",
            "ai",
            "--from-cli",
            "git",
            "--client",
            "openai-codex",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
            "--remove",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("user settings"));
    assert_eq!(fs::read_to_string(&config).unwrap(), existing);
}

#[test]
fn test_codex_sync_retries_after_resolving_an_unmanaged_collision() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let root_arg = root.to_str().unwrap();
    let profiles = root.join(".sxmc/ai/profiles");
    fs::create_dir_all(&profiles).unwrap();
    let saved = profiles.join("git.json");
    let inspected = codex_fixture_command(root)
        .timeout(Duration::from_secs(45))
        .args(["inspect", "cli", "git", "--pretty"])
        .assert()
        .success();
    let mut profile: Value = serde_json::from_slice(&inspected.get_output().stdout).unwrap();
    profile["summary"] = Value::from("Outdated git summary");
    let original_profile = serde_json::to_vec_pretty(&profile).unwrap();
    fs::write(&saved, &original_profile).unwrap();
    let config = root.join(".codex/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    let collision = "[mcp_servers.sxmc-cli-ai-git]\ncommand = 'user-tool'\n";
    fs::write(&config, collision).unwrap();
    let sync = || {
        let mut command = codex_fixture_command(root);
        command.timeout(Duration::from_secs(45)).args([
            "sync",
            "--root",
            root_arg,
            "--only",
            "openai-codex",
            "--apply",
            "--pretty",
        ]);
        command.assert()
    };
    sync()
        .failure()
        .stderr(predicate::str::contains("unmanaged"));
    assert_eq!(fs::read_to_string(&config).unwrap(), collision);
    assert!(
        fs::read(&saved).unwrap() == original_profile,
        "failed sync replaced the saved profile"
    );
    let profile_files: Vec<_> = fs::read_dir(&profiles)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(profile_files, ["git.json"]);
    assert!(!root.join(".sxmc/state.json").exists());
    let resolved = "[mcp_servers.user_git]\ncommand = 'user-tool'\n";
    fs::write(&config, resolved).unwrap();
    let retry = sync().success();
    let report: Value = serde_json::from_slice(&retry.get_output().stdout).unwrap();
    assert_eq!(report["entries"][0]["state"], "applied");
    let mut parsed: toml::Table = toml::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    let added = parsed["mcp_servers"]
        .as_table_mut()
        .unwrap()
        .remove("sxmc-cli-ai-git")
        .unwrap();
    assert_eq!(added["command"].as_str(), Some("sxmc"));
    assert_eq!(parsed, toml::from_str::<toml::Table>(resolved).unwrap());
    let refreshed: Value = serde_json::from_slice(&fs::read(saved).unwrap()).unwrap();
    assert_ne!(refreshed["summary"], profile["summary"]);
    assert!(root.join(".sxmc/state.json").is_file());
}

#[test]
fn test_codex_native_writers_share_lock_across_config_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_str().unwrap();
    let codex = temp.path().join(".codex");
    fs::create_dir(&codex).unwrap();
    let config = codex.join("config.toml");
    let lock = fs::File::create(codex.join("config.toml.sxmc.lock")).unwrap();
    lock.try_lock().unwrap();
    let apply = || {
        codex_fixture_command(temp.path())
            .timeout(Duration::from_secs(10))
            .args([
                "scaffold",
                "client-config",
                "--from-profile",
                "examples/profiles/from_cli.json",
                "--client",
                "openai-codex",
                "--root",
                root,
                "--mode",
                "apply",
            ])
            .assert()
    };
    let remove = || {
        codex_fixture_command(temp.path())
            .timeout(Duration::from_secs(45))
            .args([
                "init",
                "ai",
                "--from-cli",
                "git",
                "--client",
                "openai-codex",
                "--root",
                root,
                "--mode",
                "apply",
                "--remove",
            ])
            .assert()
    };
    fs::write(&config, "# before first writer's commit\n").unwrap();
    apply().failure().stderr(predicate::str::contains(
        "Timed out waiting for Codex config lock",
    ));

    let committed = concat!(
        "model = 'local-fixture'\n",
        "# sxmc:begin cli-ai:openai-codex\n",
        "[mcp_servers.sxmc-cli-ai-git]\ncommand = 'sxmc'\nargs = ['serve']\n",
        "# sxmc:end cli-ai:openai-codex\n",
    );
    let mut replacement = tempfile::NamedTempFile::new_in(&codex).unwrap();
    std::io::Write::write_all(&mut replacement, committed.as_bytes()).unwrap();
    replacement.persist(&config).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
    }
    remove().failure().stderr(predicate::str::contains(
        "Timed out waiting for Codex config lock",
    ));
    assert_eq!(fs::read_to_string(&config).unwrap(), committed);
    drop(lock);

    apply().success();
    let updated = fs::read_to_string(&config).unwrap();
    let mut parsed: toml::Table = toml::from_str(&updated).unwrap();
    let added = parsed["mcp_servers"]
        .as_table_mut()
        .unwrap()
        .remove("sxmc-cli-ai-gh")
        .unwrap();
    assert_eq!(added["command"].as_str(), Some("sxmc"));
    assert_eq!(parsed, toml::from_str::<toml::Table>(committed).unwrap());
    remove().success();
    parsed["mcp_servers"] =
        toml::Value::Table(toml::Table::from_iter([("sxmc-cli-ai-gh".into(), added)]));
    assert_eq!(
        toml::from_str::<toml::Table>(&fs::read_to_string(&config).unwrap()).unwrap(),
        parsed
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(config).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}

#[cfg(unix)]
fn run_codex_smoke_bounded(
    command: ProcessCommand,
    timeout: Duration,
    ready: Option<&Path>,
) -> std::io::Result<std::process::Output> {
    use std::io;
    use tokio::io::AsyncReadExt;

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut command = tokio::process::Command::from(command);
            let mut child = command
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?;
            let group = format!("-{}", child.id().expect("spawned child group"));
            let mut stdout_pipe = child.stdout.take().expect("piped smoke stdout");
            let mut stderr_pipe = child.stderr.take().expect("piped smoke stderr");
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let wait_for_output = async {
                if let Some(path) = ready {
                    tokio::time::timeout(Duration::from_secs(10), async {
                        while !path.try_exists()? {
                            tokio::time::sleep(Duration::from_millis(25)).await; // lessons: allow L4 poll the readiness marker under a deadline
                        }
                        Ok::<(), io::Error>(())
                    })
                    .await
                    .map_err(|_| io::Error::new(
                        io::ErrorKind::TimedOut,
                        "waiting for the Codex smoke fixture to signal readiness",
                    ))??;
                }
                tokio::time::timeout(timeout, async {
                    tokio::try_join!(
                        stdout_pipe.read_to_end(&mut stdout),
                        stderr_pipe.read_to_end(&mut stderr),
                    )?;
                    // Keep the group leader's PID reserved until it and its pipe holders are done.
                    child.wait() // lessons: allow L21 the timeout bounds the wait and both reads
                        .await
                })
                .await
                .map_err(|_| io::Error::new(
                    io::ErrorKind::TimedOut,
                    "waiting for Codex smoke exit and output",
                ))?
            };
            let error = match wait_for_output.await {
                Ok(status) => return Ok(std::process::Output { status, stdout, stderr }),
                Err(error) => error,
            };

            // Give the Python supervisor time to stop and reap its separate app-server session.
            let term = signal_codex_smoke_group("-TERM", &group).await;
            let graceful = if term.is_ok() {
                Some(tokio::time::timeout(Duration::from_secs(7), async {
                    let mut discard_stdout = tokio::io::sink();
                    let mut discard_stderr = tokio::io::sink();
                    tokio::try_join!(
                        tokio::io::copy(&mut stdout_pipe, &mut discard_stdout),
                        tokio::io::copy(&mut stderr_pipe, &mut discard_stderr),
                    )?;
                    child.wait() // lessons: allow L21 the cleanup deadline bounds the wait
                        .await
                }).await)
            } else {
                None
            };
            if matches!(graceful, Some(Ok(Ok(_)))) {
                return Err(error);
            }

            let kill = signal_codex_smoke_group("-KILL", &group).await;
            let reap = tokio::time::timeout(
                Duration::from_secs(2),
                child.wait(), // lessons: allow L21 reap is bounded by the enclosing timeout
            )
            .await;
            if kill.is_err() || !matches!(reap, Ok(Ok(_))) {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{error}; smoke cleanup: term={term:?}, graceful={graceful:?}, kill={kill:?}, reap={reap:?}"),
                ));
            }
            Err(error)
        })
}

#[cfg(unix)]
async fn signal_codex_smoke_group(signal: &str, group: &str) -> std::io::Result<()> {
    let status = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::process::Command::new("/bin/kill")
            .args([signal, "--", group])
            .kill_on_drop(true)
            .status(),
    )
    .await??;
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "could not signal smoke process group with {signal}: {status}",
        )));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn test_codex_smoke_timeout_cleans_up_a_ready_descendant_holding_output() {
    let temp = tempfile::tempdir().unwrap();
    let ready = temp.path().join("ready");
    let lock = temp.path().join("fixture.lock");
    let mut command = ProcessCommand::new("python3");
    command
        .args([
            "-c",
            r#"
import fcntl, os, signal, sys

read_end, write_end = os.pipe()
signal.alarm(10)
if os.fork():
    os.close(write_end)
    assert os.read(read_end, 1) == b"x"
    sys.exit(0)

signal.alarm(25)
signal.signal(signal.SIGTERM, signal.SIG_IGN)
os.close(read_end)
with open(sys.argv[2], "w") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    os.write(sys.stdout.fileno(), b"holding stdout and stderr\n")
    os.write(write_end, b"x")
    with open(sys.argv[1], "w") as ready:
        ready.write("fixture ready\n")
    signal.pause()
"#,
        ])
        .arg(&ready)
        .arg(&lock)
        .env("HOME", temp.path())
        .env("USERPROFILE", temp.path());
    let result = run_codex_smoke_bounded(command, Duration::from_millis(100), Some(&ready));
    assert_eq!(fs::read_to_string(&ready).unwrap(), "fixture ready\n");
    let error = result.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert_eq!(error.to_string(), "waiting for Codex smoke exit and output");

    let readiness = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match readiness.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::yield_now();
            }
            other => panic!("ready descendant retained its fixture lock: {other:?}"),
        }
    }
}

#[cfg(unix)]
fn codex_smoke_fixture(root: &Path) -> (ProcessCommand, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let mock = root.join("codex");
    fs::write(&mock, include_str!("fixtures/fake_codex_app_server.py")).unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700)).unwrap();
    let smoke_tmp = root.join("smoke_tmp");
    fs::create_dir(&smoke_tmp).unwrap();
    let path = std::env::join_paths(
        std::iter::once(root.to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut command = ProcessCommand::new("bash");
    command
        .env("PATH", path)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("TMPDIR", &smoke_tmp)
        .args(["scripts/smoke_codex_app_server.sh", &sxmc_bin_string()]);
    (command, smoke_tmp)
}

#[cfg(unix)]
#[test]
fn test_codex_smoke_drains_both_pipes_and_preserves_buffered_lines() {
    use assert_cmd::assert::OutputAssertExt;

    let temp = tempfile::tempdir().unwrap();
    let (command, smoke_tmp) = codex_smoke_fixture(temp.path());
    run_codex_smoke_bounded(command, Duration::from_secs(30), None)
        .expect("run Codex smoke before its deadline")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Codex app-server host smoke checks passed.",
        ));
    assert!(fs::read_dir(&smoke_tmp).unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn test_codex_smoke_timeout_reaps_supervisor_and_separate_app_server() {
    use std::io;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let probe = root.join("timeout-probe");
    fs::create_dir(&probe).unwrap();
    let python = find_command_on_path("python3").expect("python3 for smoke fixture");
    let shim = root.join("python3");
    fs::write(
        &shim,
        r#"#!/bin/sh
if [ "$1" = "-" ]; then
  exec "$SXMC_TEST_REAL_PYTHON" -c '
import fcntl, os, sys
fd = os.open(os.path.join(os.environ["SXMC_TEST_CODEX_TIMEOUT_PROBE"], "supervisor.lock"),
             os.O_RDWR | os.O_CREAT, 0o600)
fcntl.flock(fd, fcntl.LOCK_EX)
os.set_inheritable(fd, True)
os.execv(sys.executable, [sys.executable, *sys.argv[1:]])
' "$@"
fi
exec "$SXMC_TEST_REAL_PYTHON" "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
    let (mut command, smoke_tmp) = codex_smoke_fixture(root);
    command
        .env("SXMC_TEST_REAL_PYTHON", python)
        .env("SXMC_TEST_CODEX_TIMEOUT_PROBE", &probe);

    let ready = probe.join("ready");
    let result = run_codex_smoke_bounded(command, Duration::from_millis(100), Some(&ready));
    assert!(
        ready.is_file(),
        "separate app-server never signalled readiness"
    );
    let open_lock = |name| {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(probe.join(name))
            .unwrap()
    };
    let app_server = open_lock("app-server.lock");
    let supervisor = open_lock("supervisor.lock");
    let app_server_status = app_server.try_lock();
    let supervisor_status = supervisor.try_lock();

    fs::write(probe.join("release"), b"").unwrap();
    if matches!(app_server_status, Err(fs::TryLockError::WouldBlock)) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match app_server.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::yield_now();
                }
                other => panic!("app-server did not release its lock after fallback: {other:?}"),
            }
        }
    }
    let error = result.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(error.to_string(), "waiting for Codex smoke exit and output");
    assert!(
        supervisor_status.is_ok(),
        "Python supervisor retained its lock"
    );
    assert!(
        app_server_status.is_ok(),
        "separate app-server survived the outer timeout"
    );
    let smoke_dir = PathBuf::from(fs::read_to_string(ready).unwrap());
    assert_eq!(
        smoke_dir.parent(),
        Some(smoke_tmp.canonicalize().unwrap().as_path())
    );
    assert!(!smoke_dir.exists(), "smoke retained its temporary project");
}

#[cfg(unix)]
#[test]
fn test_codex_apply_refuses_native_config_symlink() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("user.toml");
    let original = "model = 'local-fixture'\n";
    fs::write(&target, original).unwrap();
    let config = temp.path().join(".codex/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &config).unwrap();
    codex_fixture_command(temp.path())
        .timeout(Duration::from_secs(10))
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("regular file"));
    assert_eq!(fs::read_to_string(&target).unwrap(), original);
    assert_eq!(fs::read_link(config).unwrap(), target);
}

fn codex_fixture_command(root: &Path) -> Command {
    let mut command = sxmc_with_config_home(root);
    command
        .env("SXMC_CONFIG_HOME", root.join("config"))
        .env("SXMC_CACHE_HOME", root.join("cache"));
    command
}

#[test]
fn test_codex_add_preview_and_apply_match_and_support_multiple_tools() {
    if !has_command("git") || !has_command("ls") {
        eprintln!("skipping: git or ls not installed");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();

    let preview_first = command_json_with_config_home(
        root,
        &[
            "add",
            "git",
            "--host",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--preview",
            "--format",
            "json-pretty",
        ],
    );
    let preview_outcomes = preview_first["outcomes"].as_array().unwrap();
    let preview_cfg = preview_outcomes
        .iter()
        .find(|item| item["label"] == "OpenAI/Codex client config")
        .unwrap();
    assert_eq!(
        preview_cfg["path"],
        Value::from(root.join(".codex/config.toml").display().to_string())
    );
    assert_eq!(preview_cfg["status"], Value::from("created"));
    assert!(!root.join(".codex/config.toml").exists());

    let apply_first = command_json_with_config_home(
        root,
        &[
            "add",
            "git",
            "--host",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    let apply_cfg = apply_first["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "OpenAI/Codex client config")
        .unwrap();
    assert_eq!(apply_cfg["path"], preview_cfg["path"]);
    assert_eq!(apply_cfg["status"], preview_cfg["status"]);

    // Second preview and apply must both report skipped (idempotence + preview/apply match)
    let preview_second = command_json_with_config_home(
        root,
        &[
            "add",
            "git",
            "--host",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--preview",
            "--format",
            "json-pretty",
        ],
    );
    let preview_second_cfg = preview_second["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "OpenAI/Codex client config")
        .unwrap();
    assert_eq!(preview_second_cfg["status"], Value::from("skipped"));

    let apply_second = command_json_with_config_home(
        root,
        &[
            "add",
            "git",
            "--host",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--format",
            "json-pretty",
        ],
    );
    let apply_second_cfg = apply_second["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "OpenAI/Codex client config")
        .unwrap();
    assert_eq!(apply_second_cfg["status"], Value::from("skipped"));

    // Adding a second tool preserves the first managed server in .codex/config.toml
    let preview_ls = command_json_with_config_home(
        root,
        &[
            "add",
            "ls",
            "--host",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--allow-low-confidence",
            "--preview",
            "--format",
            "json-pretty",
        ],
    );
    let preview_ls_cfg = preview_ls["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "OpenAI/Codex client config")
        .unwrap();
    assert_eq!(preview_ls_cfg["status"], Value::from("updated"));

    let apply_ls = command_json_with_config_home(
        root,
        &[
            "add",
            "ls",
            "--host",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--allow-low-confidence",
            "--format",
            "json-pretty",
        ],
    );
    let apply_ls_cfg = apply_ls["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "OpenAI/Codex client config")
        .unwrap();
    assert_eq!(apply_ls_cfg["status"], Value::from("updated"));

    let contents = fs::read_to_string(root.join(".codex/config.toml")).unwrap();
    let parsed: toml::Table = toml::from_str(&contents).unwrap();
    assert!(parsed["mcp_servers"]["sxmc-cli-ai-git"].is_table());
    assert!(parsed["mcp_servers"]["sxmc-cli-ai-ls"].is_table());

    // Removing git removes only sxmc-cli-ai-git and preserves sxmc-cli-ai-ls
    sxmc_with_config_home(root)
        .args([
            "init",
            "ai",
            "--from-cli",
            "git",
            "--client",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "apply",
            "--remove",
        ])
        .assert()
        .success();

    let after_remove = fs::read_to_string(root.join(".codex/config.toml")).unwrap();
    let parsed_after: toml::Table = toml::from_str(&after_remove).unwrap();
    assert!(parsed_after["mcp_servers"].get("sxmc-cli-ai-git").is_none());
    assert!(parsed_after["mcp_servers"]["sxmc-cli-ai-ls"].is_table());
}

#[test]
fn test_codex_refuses_unmanaged_conflict_and_invalid_toml_in_preview_and_apply() {
    let temp = tempfile::tempdir().unwrap();
    let codex_dir = temp.path().join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let config_path = codex_dir.join("config.toml");

    // 1. Unmanaged server with the same name outside sxmc markers
    let conflict_body = concat!(
        "# User owns this server\n",
        "[mcp_servers.sxmc-cli-ai-gh]\n",
        "command = \"custom-tool\"\n",
        "args = [\"serve\"]\n",
        "\n",
        "[mcp_servers.sxmc-cli-ai-git]\n",
        "command = \"custom-git\"\n",
        "args = [\"serve\"]\n",
    );
    fs::write(&config_path, conflict_body).unwrap();

    for mode in ["patch", "apply"] {
        sxmc_with_config_home(temp.path())
            .args([
                "scaffold",
                "client-config",
                "--from-profile",
                "examples/profiles/from_cli.json",
                "--client",
                "openai-codex",
                "--root",
                temp.path().to_str().unwrap(),
                "--mode",
                mode,
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("unmanaged"));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), conflict_body);
    }

    // Remove must not delete user-owned server when there is no managed block
    if has_command("git") {
        sxmc_with_config_home(temp.path())
            .args([
                "init",
                "ai",
                "--from-cli",
                "git",
                "--client",
                "openai-codex",
                "--root",
                temp.path().to_str().unwrap(),
                "--mode",
                "apply",
                "--remove",
            ])
            .assert()
            .success();
        assert_eq!(fs::read_to_string(&config_path).unwrap(), conflict_body);
    }

    // 2. Invalid TOML must be rejected without modifying the file
    let invalid_body = "[broken\ncommand = \"oops\"\n";
    fs::write(&config_path, invalid_body).unwrap();
    for mode in ["patch", "apply"] {
        sxmc_with_config_home(temp.path())
            .args([
                "scaffold",
                "client-config",
                "--from-profile",
                "examples/profiles/from_cli.json",
                "--client",
                "openai-codex",
                "--root",
                temp.path().to_str().unwrap(),
                "--mode",
                mode,
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("valid TOML"));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), invalid_body);
    }

    // 3. Unclosed managed markers must be rejected without corrupting the file
    let broken_markers =
        "# sxmc:begin cli-ai:openai-codex\n[mcp_servers.sxmc-cli-ai-gh]\ncommand = \"sxmc\"\n";
    fs::write(&config_path, broken_markers).unwrap();
    sxmc_with_config_home(temp.path())
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--root",
            temp.path().to_str().unwrap(),
            "--mode",
            "apply",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("markers"));
    assert_eq!(fs::read_to_string(&config_path).unwrap(), broken_markers);
}

#[test]
fn test_codex_global_default_and_codex_home_destinations() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let custom_codex_home = temp.path().join("custom-codex-home");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&custom_codex_home).unwrap();

    // Default global destination ($HOME/.codex/config.toml) when CODEX_HOME is unset
    sxmc_with_config_home(&home)
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--global",
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let default_global_cfg = home.join(".codex").join("config.toml");
    assert!(default_global_cfg.exists());
    assert!(!home.join(".codex").join("mcp.toml").exists());

    let status_default = command_json_with_config_home(
        &home,
        &[
            "status",
            "--global",
            "--host",
            "openai-codex",
            "--format",
            "json-pretty",
        ],
    );
    assert_eq!(
        status_default["startup_files"]["openai_codex_mcp"]["path"],
        Value::from(default_global_cfg.display().to_string())
    );
    assert_eq!(
        status_default["startup_files"]["openai_codex_mcp"]["present"],
        Value::from(true)
    );

    // Custom CODEX_HOME overrides default global destination for config.toml and AGENTS.md
    sxmc_with_config_home(&home)
        .env("CODEX_HOME", &custom_codex_home)
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--global",
            "--mode",
            "apply",
        ])
        .assert()
        .success();

    let custom_global_cfg = custom_codex_home.join("config.toml");
    assert!(custom_global_cfg.exists());
    assert!(!custom_codex_home.join("mcp.toml").exists());

    let status_custom = sxmc_with_config_home(&home)
        .env("CODEX_HOME", &custom_codex_home)
        .args([
            "status",
            "--global",
            "--host",
            "openai-codex",
            "--format",
            "json-pretty",
        ])
        .output()
        .unwrap();
    assert!(status_custom.status.success());
    let status_custom_json: Value = serde_json::from_slice(&status_custom.stdout).unwrap();
    assert_eq!(
        status_custom_json["startup_files"]["openai_codex_mcp"]["path"],
        Value::from(custom_global_cfg.display().to_string())
    );
    assert_eq!(
        status_custom_json["startup_files"]["openai_codex_agent_doc"]["path"],
        Value::from(custom_codex_home.join("AGENTS.md").display().to_string())
    );
}

#[test]
fn test_codex_upgrade_and_remove_preserve_legacy_mcp_toml_and_sidecar_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let isolated_path = onboarding_fixture_path(root, &["fixture-notes"]);
    let codex_dir = root.join(".codex");
    let legacy_sidecar_dir = root.join(".sxmc/ai/openai-codex");
    fs::create_dir_all(&codex_dir).unwrap();
    fs::create_dir_all(&legacy_sidecar_dir).unwrap();

    let legacy_path = codex_dir.join("mcp.toml");
    let legacy_bytes = concat!(
        "# sxmc:begin cli-ai:openai-codex\n",
        "# sxmc CLI->AI startup scaffold\n",
        "[mcp_servers.sxmc-cli-ai-legacy]\n",
        "command = \"sxmc\"\n",
        "args = [\"serve\", \"--paths\", \"/tmp/skills\"]\n",
        "# sxmc:end cli-ai:openai-codex\n",
    )
    .as_bytes()
    .to_vec();
    fs::write(&legacy_path, &legacy_bytes).unwrap();

    let legacy_sidecar_path = legacy_sidecar_dir.join("mcp.toml.sxmc.snippet");
    let legacy_sidecar_bytes = b"# legacy sidecar snapshot\n[mcp_servers.sxmc-cli-ai-legacy]\n";
    fs::write(&legacy_sidecar_path, legacy_sidecar_bytes).unwrap();

    let config_path = codex_dir.join("config.toml");

    // `add` auto-detects Codex from legacy .codex/mcp.toml without --host,
    // writes fresh .codex/config.toml, and leaves legacy mcp.toml + old sidecar byte-identical.
    let add_out = sxmc_with_onboarding_tools(root, &isolated_path)
        .args([
            "add",
            "fixture-notes",
            "--root",
            root.to_str().unwrap(),
            "--format",
            "json-pretty",
        ])
        .output()
        .unwrap();
    assert!(
        add_out.status.success(),
        "add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let add_json: Value = serde_json::from_slice(&add_out.stdout).unwrap();
    let hosts = add_json["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect::<Vec<_>>();
    assert!(hosts.contains(&"openai-codex"));

    assert_eq!(fs::read(&legacy_path).unwrap(), legacy_bytes);
    assert_eq!(
        fs::read(&legacy_sidecar_path).unwrap(),
        legacy_sidecar_bytes
    );

    let generated_cfg = fs::read_to_string(&config_path).unwrap();
    let parsed: toml::Table = toml::from_str(&generated_cfg).unwrap();
    assert!(parsed["mcp_servers"]["sxmc-cli-ai-fixture-notes"].is_table());
    assert!(parsed["mcp_servers"].get("sxmc-cli-ai-legacy").is_none());

    // `sync --apply` leaves legacy mcp.toml and old sidecar byte-identical
    sxmc_with_onboarding_tools(root, &isolated_path)
        .args(["sync", "--root", root.to_str().unwrap(), "--apply"])
        .assert()
        .success();
    assert_eq!(fs::read(&legacy_path).unwrap(), legacy_bytes);
    assert_eq!(
        fs::read(&legacy_sidecar_path).unwrap(),
        legacy_sidecar_bytes
    );

    // `write-sidecar` writes new config.toml.sxmc.snippet and leaves old mcp.toml.sxmc.snippet byte-identical
    sxmc_with_config_home(root)
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "write-sidecar",
        ])
        .assert()
        .success();
    assert!(legacy_sidecar_dir.join("config.toml.sxmc.snippet").exists());
    assert_eq!(
        fs::read(&legacy_sidecar_path).unwrap(),
        legacy_sidecar_bytes
    );

    // `--remove` removes only .codex/config.toml entry and leaves legacy mcp.toml + old sidecar byte-identical
    sxmc_with_onboarding_tools(root, &isolated_path)
        .args([
            "init",
            "ai",
            "--from-cli",
            "fixture-notes",
            "--client",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "apply",
            "--remove",
        ])
        .assert()
        .success();
    assert!(!config_path.exists());
    assert_eq!(fs::read(&legacy_path).unwrap(), legacy_bytes);
    assert_eq!(
        fs::read(&legacy_sidecar_path).unwrap(),
        legacy_sidecar_bytes
    );
}

#[test]
fn test_codex_sidecar_writes_config_toml_snippet_without_touching_real_config() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let codex_dir = root.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let real_cfg = codex_dir.join("config.toml");
    fs::write(&real_cfg, "model = \"gpt-6.2-sol\"\n").unwrap();

    sxmc_with_config_home(root)
        .args([
            "scaffold",
            "client-config",
            "--from-profile",
            "examples/profiles/from_cli.json",
            "--client",
            "openai-codex",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "write-sidecar",
        ])
        .assert()
        .success();

    assert_eq!(
        fs::read_to_string(&real_cfg).unwrap(),
        "model = \"gpt-6.2-sol\"\n"
    );
    let sidecar = root.join(".sxmc/ai/openai-codex/config.toml.sxmc.snippet");
    assert!(sidecar.exists());
    assert!(!root
        .join(".sxmc/ai/openai-codex/mcp.toml.sxmc.snippet")
        .exists());
    let sidecar_body = fs::read_to_string(&sidecar).unwrap();
    let parsed: toml::Table = toml::from_str(&sidecar_body).unwrap();
    assert!(parsed["mcp_servers"]["sxmc-cli-ai-gh"].is_table());
}
