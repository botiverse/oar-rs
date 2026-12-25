//! A short query must not stop Claude between a login refresh and its save.
#![cfg(unix)]
mod common;
use common::*;
use oar::*;
use std::{fs, time::Duration};
use tokio::time::{sleep, timeout};

fn due_login() -> (tempfile::TempDir, Installation, QueryOptions) {
    let d = tempfile::tempdir().unwrap();
    fs::write(
        d.path().join(".credentials.json"),
        r#"{"claudeAiOauth":{"refreshToken":"retired","expiresAt":100}}"#,
    )
    .unwrap();
    let i = local_fixture(d.path(), "claude-refresh.mjs", "2.1.355");
    let q = QueryOptions::new(d.path()).env("CLAUDE_CONFIG_DIR", d.path().to_str().unwrap());
    (d, i, q)
}
fn saved(d: &tempfile::TempDir) -> bool {
    fs::read_to_string(d.path().join(".credentials.json"))
        .unwrap()
        .contains("rotated")
}
async fn refresh_started(d: &tempfile::TempDir) {
    while !d.path().join(".oauth_refresh.lock").exists() {
        sleep(Duration::from_millis(20)).await
    }
}

#[tokio::test]
async fn queries_let_claude_save_a_login_refresh() {
    let claude = claude_runtime();
    let ((a, i, q), (b, j, r), (c, k, s)) = (due_login(), due_login(), due_login());
    let (models, skills, usage) =
        tokio::join!(claude.list_models(&i, &q), claude.skills(&j, &r), async {
            claude.account_usage(&k, &s.into()).await
        },);
    models.unwrap();
    skills.unwrap();
    usage.unwrap();
    assert_eq!([saved(&a), saved(&b), saved(&c)], [true; 3]);
}
#[tokio::test]
async fn a_dropped_query_lets_claude_save_a_login_refresh() {
    let (d, i, q) = due_login();
    let q = q.env("FAKE_CLAUDE_SILENT", "1");
    let claude = claude_runtime();
    tokio::select! {
        r = claude.list_models(&i, &q) => panic!("{r:?}"),
        () = refresh_started(&d) => {}
    }
    assert!(!saved(&d));
    timeout(Duration::from_secs(5), async {
        while !saved(&d) {
            sleep(Duration::from_millis(50)).await
        }
    })
    .await
    .expect("Claude was stopped before the save");
}
