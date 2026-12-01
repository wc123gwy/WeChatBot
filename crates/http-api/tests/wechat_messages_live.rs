//! Explicit one-shot acceptance on the authorized bot account and test group.
#![cfg(windows)]
use serde_json::{Value, json};
use std::{
    io::{Seek, Write},
    sync::Arc,
    time::{Duration, Instant},
};
use werc_application::{
    Application,
    ports::{CapabilityProvider, Repository},
};
use werc_infrastructure::SqliteRepository;
use werc_wechat_win::{WindowsWechatProvider, native_messages::NativeFileHelperProvider};

fn save(file: &mut std::fs::File, value: &Value) {
    file.set_len(0).unwrap();
    file.rewind().unwrap();
    write!(file, "{value}").unwrap();
    file.sync_all().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "one real message is sent to the explicitly supplied authorized group"]
async fn product_http_send_and_incoming_messages() {
    let pid = std::env::var("WERC_SETTINGS_TEST_PID")
        .unwrap()
        .parse()
        .unwrap();
    let host = std::path::PathBuf::from(std::env::var("WERC_SETTINGS_HOST").unwrap());
    let hash = std::env::var("WERC_SETTINGS_HOST_SHA256").unwrap();
    let exe = std::env::var("WERC_SETTINGS_WECHAT_EXE").unwrap();
    let private = std::env::var("WERC_LIVE_PRIVATE_TARGET").unwrap();
    let group = std::env::var("WERC_LIVE_GROUP_TARGET").unwrap();
    let report_path = std::env::var("WERC_LIVE_MESSAGES_RESULT").unwrap();
    let repo = Arc::new(SqliteRepository::in_memory().unwrap());
    let registration = Application::new(repo.clone(), Arc::new(WindowsWechatProvider));
    let account = registration.register_account_local("消息隔离验收").unwrap();
    registration.bind_client_local(&account.id, &exe).unwrap();
    let native =
        Arc::new(NativeFileHelperProvider::connect(&account.id, &host, &hash, pid, &exe).unwrap());
    let app = Arc::new(Application::new(repo.clone(), native.clone()));
    let token = app
        .issue_token_local(
            "live message acceptance",
            vec![account.id.clone()],
            [
                "messages:send",
                "messages:read",
                "messages:execute",
                "operations:create",
                "operations:read",
                "media:read",
                "media:write",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            1,
        )
        .unwrap();
    app.enable_api(true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let routes = werc_http_api::router(app.clone());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = reqwest::Client::new();
    // Do not replay after a lost response: this file is created before submission.
    let mut report_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(report_path)
        .unwrap();
    let listen_only = std::env::var_os("WERC_LIVE_LISTEN_ONLY").is_some();
    let mut report = json!({"send":if listen_only {"not_requested"} else {"not_submitted"}, "incoming":[], "image_download":"not_tested"});
    save(&mut report_file, &report);
    if !listen_only {
        let id = uuid::Uuid::new_v4().to_string();
        let body = format!("WeRC 4.2.1.11 正式接口验证 {id}");
        let response = client
            .post(format!("{url}/api/v1/messages/send-text"))
            .bearer_auth(&token.secret)
            .header("idempotency-key", format!("werc-live-{id}"))
            .header("Content-Type", "application/json")
            .body(
                json!({"account_id":account.id,"username":group,"text":body,"wait_seconds":0})
                    .to_string(),
            )
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "send request failed: {}",
            response.status()
        );
        let response: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert_eq!(response["data"]["state"], "queued");
        let outbox_id = response["data"]["metadata"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        report["send"] = json!("created_submission_pending");
        save(&mut report_file, &report);
        assert!(app.run_send_once_local().unwrap());
        report["send"] = json!("submitted_callback_pending");
        save(&mut report_file, &report);
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = app.reconcile_send_local(&account.id, &outbox_id);
            if let Some(bytes) = repo.send_receipt(&account.id, &outbox_id).unwrap() {
                let clear = native
                    .unprotect_key(
                        &format!("WeRC/outbox-receipt/v1/{}/{}", account.id, outbox_id),
                        &bytes,
                    )
                    .unwrap();
                let receipt: Value = serde_json::from_slice(&clear).unwrap();
                let reference = receipt["provider_reference"].as_str().unwrap_or("");
                if reference == "native-callback:2"
                    || werc_domain::outbox::NativeMessageIdentity::parse(reference).is_some()
                {
                    report["send"] = json!("native_callback_or_identity_observed");
                    break;
                }
            }
        }
        save(&mut report_file, &report);
    }
    println!("PRODUCT_LISTENER_READY");
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut cursor = 0;
    while Instant::now() < deadline {
        app.receive_once_local(&account.id).unwrap();
        let response = client
            .get(format!(
                "{url}/api/v1/messages/native?account_id={}&after={cursor}",
                account.id
            ))
            .bearer_auth(&token.secret)
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "receive query failed: {}",
            response.status()
        );
        let page: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        for row in page["data"].as_array().unwrap() {
            let conversation = row["payload"]["route"]["conversation"]
                .as_str()
                .unwrap_or("");
            let target = if conversation == private {
                "private"
            } else if conversation == group {
                "group"
            } else {
                continue;
            };
            if row["payload"]["route"]["sender"] == row["payload"]["sender_id"] {
                continue;
            }
            let kind = row["payload"]["message"]["message_type"]
                .as_u64()
                .unwrap_or(1);
            if row["payload"]["message"]["native_message_id"]
                .as_str()
                .is_some_and(|s| s != "0")
            {
                let entry = json!({"target":target,"type":kind});
                if !report["incoming"].as_array().unwrap().contains(&entry) {
                    report["incoming"].as_array_mut().unwrap().push(entry);
                }
                if target == "private" && kind == 3 && report["image_download"] == "not_tested" {
                    let position = row["position"].as_i64().unwrap();
                    let result = client
                        .post(format!(
                            "{url}/api/v1/messages/native/{position}/image?account_id={}",
                            account.id
                        ))
                        .bearer_auth(&token.secret)
                        .send()
                        .await
                        .unwrap();
                    report["image_download"] = json!(if result.status().is_success() {
                        "http_success"
                    } else {
                        "http_failed"
                    });
                }
            }
        }
        cursor = page["next_cursor"].as_i64().unwrap_or(cursor);
        save(&mut report_file, &report);
        let seen = report["incoming"].as_array().unwrap();
        if [
            ("private", 1),
            ("private", 3),
            ("private", 47),
            ("group", 1),
        ]
        .iter()
        .all(|(target, kind)| seen.contains(&json!({"target":target,"type":kind})))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let seen = report["incoming"].as_array().unwrap();
    let complete = [
        ("private", 1),
        ("private", 3),
        ("private", 47),
        ("group", 1),
    ]
    .iter()
    .all(|(target, kind)| seen.contains(&json!({"target":target,"type":kind})))
        && report["image_download"] == "http_success";
    report["listener_finished"] = json!(true);
    report["complete"] = json!(complete);
    save(&mut report_file, &report);
    server.abort();
    assert!(
        complete,
        "real incoming sample verification was incomplete; see redacted report"
    );
}
