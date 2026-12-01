//! Explicit one-shot media acceptance against the authorized bot account.
#![cfg(windows)]
use serde_json::{Value, json};
use std::{
    io::{Seek, Write},
    sync::Arc,
    time::Duration,
};
use werc_application::{
    Application,
    ports::{CapabilityProvider, Repository},
};
use werc_infrastructure::SqliteRepository;
use werc_wechat_win::{WindowsWechatProvider, managed_messages::ManagedWindowsWechatProvider};

fn save(file: &mut std::fs::File, value: &Value) {
    file.set_len(0).unwrap();
    file.rewind().unwrap();
    write!(file, "{value}").unwrap();
    file.sync_all().unwrap();
}

fn wav() -> Vec<u8> {
    let samples = 16000u32;
    let mut data = b"RIFF".to_vec();
    data.extend((36 + samples * 2).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(16000u32.to_le_bytes());
    data.extend(32000u32.to_le_bytes());
    data.extend(2u16.to_le_bytes());
    data.extend(16u16.to_le_bytes());
    data.extend(b"data");
    data.extend((samples * 2).to_le_bytes());
    for i in 0..samples {
        let sample =
            (1600.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 16000.0).sin()) as i16;
        data.extend(sample.to_le_bytes());
    }
    data
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "sends five real test media once to the explicitly authorized conversations"]
async fn real_http_media_send_once() {
    let pid = std::env::var("WERC_SETTINGS_TEST_PID")
        .unwrap()
        .parse()
        .unwrap();
    let host = std::path::PathBuf::from(std::env::var("WERC_SETTINGS_HOST").unwrap());
    let hash = std::env::var("WERC_SETTINGS_HOST_SHA256").unwrap();
    let exe = std::env::var("WERC_SETTINGS_WECHAT_EXE").unwrap();
    let private = std::env::var("WERC_LIVE_PRIVATE_TARGET").unwrap();
    let group = std::env::var("WERC_LIVE_GROUP_TARGET").unwrap();
    let report_path = std::env::var("WERC_LIVE_MEDIA_RESULT").unwrap();
    let repo = Arc::new(SqliteRepository::in_memory().unwrap());
    let registration = Application::new(repo.clone(), Arc::new(WindowsWechatProvider));
    let account = registration.register_account_local("媒体隔离验收").unwrap();
    registration.bind_client_local(&account.id, &exe).unwrap();
    let native = Arc::new(ManagedWindowsWechatProvider::default());
    native
        .connect_pinned(&account.id, &host, &hash, pid, &exe)
        .unwrap();
    native.mark_ready(&account.id).unwrap();
    let app = Arc::new(Application::new(repo.clone(), native.clone()));
    let token = app
        .issue_token_local(
            "live media acceptance",
            vec![account.id.clone()],
            [
                "messages:send_image",
                "messages:send_file",
                "messages:send_voice",
                "messages:send_video",
                "messages:send_emoticon",
                "messages:execute",
                "operations:create",
                "operations:read",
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
    // Refuse to replay after any failure or lost response.
    let mut report_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(report_path)
        .unwrap();
    let mut report = json!({"tests":[]});
    save(&mut report_file, &report);
    let client = reqwest::Client::new();
    let cases: Vec<(&str, &str, &str, &str, &str, Vec<u8>)> = vec![
        (
            "image",
            "images",
            "send-image",
            "image.png",
            &private,
            include_bytes!("../../../tests/fixtures/owned-image.png").to_vec(),
        ),
        (
            "file",
            "files",
            "send-file",
            "WeRC-product-42111-test.txt",
            &group,
            b"WeRC 4.2.1.11 product media acceptance\n".to_vec(),
        ),
        ("voice", "audio", "send-voice", "voice.wav", &private, wav()),
        (
            "video",
            "videos",
            "send-video",
            "WeRC-product-42111-test.mp4",
            &group,
            include_bytes!("../../../tests/fixtures/owned-send-video.mp4").to_vec(),
        ),
        (
            "emoticon",
            "emoticons",
            "send-emoticon",
            "WeRC-product-42111-test.gif",
            &private,
            include_bytes!("../../../tests/fixtures/owned-send-emoticon.gif").to_vec(),
        ),
    ];
    for (name, media, endpoint, filename, target, bytes) in cases {
        let boundary = "werc-live-media-boundary";
        let mut multipart = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
        multipart.extend(bytes);
        multipart.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
        let response = client
            .post(format!(
                "{url}/api/v1/media/{media}?account_id={}",
                account.id
            ))
            .bearer_auth(&token.secret)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(multipart)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let value: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert!(
            status.is_success(),
            "{name} upload failed: {status}, {value}"
        );
        let asset_id = value["data"]["id"].as_str().unwrap();
        let index = report["tests"].as_array().unwrap().len();
        report["tests"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":name,"stage":"submission_pending"}));
        save(&mut report_file, &report);
        let response = client
            .post(format!("{url}/api/v1/messages/{endpoint}"))
            .bearer_auth(&token.secret)
            .header(
                "Idempotency-Key",
                format!("werc-media-{}", uuid::Uuid::new_v4()),
            )
            .header("Content-Type", "application/json")
            .body(
                json!({"account_id":account.id,"username":target,"asset_id":asset_id}).to_string(),
            )
            .send()
            .await
            .unwrap();
        let status = response.status();
        let value: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        if !status.is_success() {
            report["tests"][index]["stage"] = json!("creation_rejected");
            report["tests"][index]["error_code"] = value["error"]["code"].clone();
            save(&mut report_file, &report);
        }
        assert!(
            status.is_success(),
            "{name} send creation failed: {status}, {value}"
        );
        assert_eq!(value["data"]["state"], "queued");
        let id = value["data"]["metadata"]["id"].as_str().unwrap();
        report["tests"][index]["stage"] = json!("queued");
        report["tests"][index]["created_unix"] = json!(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        );
        save(&mut report_file, &report);
        // Exactly one execution. Native callbacks may complete after this method returns.
        assert!(app.run_send_once_local().unwrap());
        report["tests"][index]["stage"] = json!("submitted");
        save(&mut report_file, &report);
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let state = repo.send_status(&account.id, id).unwrap();
            if matches!(
                state.state,
                werc_domain::outbox::SendState::Unknown
                    | werc_domain::outbox::SendState::ServerAccepted
            ) {
                let _ = app.reconcile_send_local(&account.id, id);
            }
        }
        let state = repo.send_status(&account.id, id).unwrap();
        report["tests"][index]["state"] = serde_json::to_value(state.state).unwrap();
        report["tests"][index]["error_code"] = json!(state.error_code);
        if let Some(bytes) = repo.send_receipt(&account.id, id).unwrap() {
            let clear = native
                .unprotect_key(
                    &format!("WeRC/outbox-receipt/v1/{}/{}", account.id, id),
                    &bytes,
                )
                .unwrap();
            let receipt: Value = serde_json::from_slice(&clear).unwrap();
            let reference = receipt["provider_reference"].as_str().unwrap_or("");
            report["tests"][index]["exact_native_identity_captured"] =
                json!(werc_domain::outbox::NativeMessageIdentity::parse(reference).is_some());
            report["tests"][index]["native_return_observed"] = json!(
                reference.starts_with("native-")
                    || werc_domain::outbox::NativeMessageIdentity::parse(reference).is_some()
            );
        }
        save(&mut report_file, &report);
        assert!(
            state.attempt_id.is_some(),
            "{name} did not reach native submission"
        );
        assert!(
            state.error_code.is_none(),
            "{name} reported a submission error"
        );
    }
    server.abort();
}
