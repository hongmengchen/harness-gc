#![cfg(windows)]
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

#[test]
fn desk_binds_confirmation_to_one_reviewed_plan() {
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = std::path::absolute(temp.path()).unwrap();
    let project = home.join("fixture");
    let modules = project.join("node_modules");
    fs::create_dir_all(&modules).unwrap();
    fs::write(project.join("package.json"), "{}").unwrap();
    fs::write(modules.join("sample"), [1u8; 8192]).unwrap();
    let config = home.join(".config/hmck/harness-gc");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "[scan]\nolder='0s'\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_harness-gc"))
        .arg("hd-service")
        .env("USERPROFILE", &home)
        .env("LOCALAPPDATA", &home)
        .env("TEMP", &home)
        .env("TMP", &home)
        .current_dir(&home)
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut call = |method: &str, args: Value| {
        let mut message = json!({"protocol":2,"id":"1","method":method,"args":args});
        for _ in 0..200 {
            writeln!(child.stdin.as_mut().unwrap(), "{message}").unwrap();
            let response: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            if response["value"]["phase"] == "scanning" {
                let p = &response["value"]["progress"];
                assert!(p["entries"].is_u64() && p["elapsed_seconds"].is_u64());
                assert!(p["completed"].as_u64().unwrap() <= p["total"].as_u64().unwrap());
            }
            if !matches!(
                response["value"]["phase"].as_str(),
                Some("scanning" | "planning" | "applying")
            ) {
                return response;
            }
            thread::sleep(Duration::from_millis(40));
            message = json!({"protocol":2,"id":"2","method":"status","args":[]});
        }
        panic!("HD worker timed out");
    };
    assert_eq!(call("$hello", json!([]))["value"]["id"], "harness-gc");
    let result = call("scan", json!(["artifacts", project]));
    let id = &result["value"]["scan"]["targets"][0]["id"];
    assert!(id.is_string(), "{result:?}");
    assert!(call("preview", json!([["unknown"], "permanent"]))["error"].is_string());
    let args = json!([[id], "permanent"]);
    let review = call("preview", args.clone());
    assert_eq!(
        review["value"]["execution"]["items"][0]["approved"][0]["path"],
        json!(modules)
    );
    call("dismiss", json!([]));
    let next = call("preview", args);
    assert!(call("apply", json!([review["value"]["key"]]))["error"].is_string());
    assert!(modules.exists());
    let confirmation = json!([next["value"]["key"]]);
    let done = call("apply", confirmation.clone());
    assert_eq!(
        done["value"]["execution"]["items"][0]["status"], "removed",
        "{done:?}"
    );
    assert!(call("apply", confirmation)["error"].is_string());
    assert!(!modules.exists() && project.join("package.json").exists());
    assert!(child.wait().unwrap().success());
}
