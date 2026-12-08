use super::*;
use werc_application::{
    conversation_media::ConversationMediaSelection, live_conversation::ConversationCommand as C,
    quote_send::ClientQuote, recipients::RecipientSelection,
};

#[test]
fn client_quote_authenticates_source_queues_once_and_retries_after_view_clear() {
    let f = Fixture::new();
    let parent = f.prepare().unwrap();
    let target = "owned-bot-quote";
    let page = f
        .app
        .live_conversation_local(
            &f.account,
            C::Open {
                parent_view_id: parent.view_id,
                username: target.into(),
            },
            "owned-bot-quote-open",
        )
        .unwrap()
        .unwrap();
    f.app
        .prepare_recipient_local(
            &f.account,
            RecipientSelection {
                view_id: page.messages.view_id.clone(),
                multi: false,
            },
        )
        .unwrap();
    let token = f
        .app
        .issue_token_local(
            "自动化测试引用客户端",
            vec![f.account.clone()],
            [
                "messages:send",
                "messages:read",
                "messages:execute",
                "operations:create",
                "operations:read",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            1,
        )
        .unwrap();
    f.app.enable_api(true);
    let principal = f.app.authenticate(&token.secret).unwrap();
    let mut input = ClientQuote {
        username: target.into(),
        server_id: page.messages.rows[0].server_id.clone(),
        position: None,
        selection: Some(ConversationMediaSelection {
            view_id: page.messages.view_id.clone(),
            local_id: page.messages.rows[0].local_id.clone(),
            source: None,
        }),
        text: "自动化测试：引用接入".into(),
        idempotency_key: "owned-bot-quote-task".into(),
    };
    let server = input.server_id.clone();
    input.server_id = Some("123".into());
    assert_eq!(
        f.app
            .create_quote_send(&principal, &f.account, &input)
            .unwrap_err()
            .code,
        "QUOTE_SOURCE_INVALID"
    );
    input.server_id = server;
    let draft = f
        .app
        .create_quote_send(&principal, &f.account, &input)
        .unwrap();
    assert_eq!(draft.state, SendState::Queued);
    assert_eq!(draft.metadata.creator_id, principal.id);
    let submitted = f
        .app
        .execute_send_local(&f.account, &draft.metadata.id)
        .unwrap();
    assert_eq!(submitted.state, SendState::Unknown);
    // Losing a source view does not cause another submission of the same authenticated quote.
    input.selection.as_mut().unwrap().view_id = "expired-view".into();
    f.reader.context.lock().unwrap().epoch = "new-connection".into();
    assert_eq!(
        f.app
            .create_quote_send(&principal, &f.account, &input)
            .unwrap()
            .attempt_id,
        submitted.attempt_id
    );
    input.server_id = Some("456".into());
    assert_eq!(
        f.app
            .create_quote_send(&principal, &f.account, &input)
            .unwrap_err()
            .code,
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(f.reader.quote_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn native_position_quotes_bind_exact_group_and_private_sources() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use werc_domain::receive::{ReceivedRoute, ReceivedText};

    let f = Fixture::new();
    let private = "owned-friend";
    let group = "owned-group@chatroom";
    *f.reader.recipients.lock().unwrap() = vec![private.into(), group.into()];
    f.reader
        .recipient_lease_epochs
        .store(true, Ordering::SeqCst);
    f.reader
        .auto_sources
        .lock()
        .unwrap()
        .push(f.database.to_string_lossy().into_owned());
    let token = f
        .app
        .issue_token_local(
            "quote position",
            vec![f.account.clone()],
            [
                "messages:send",
                "messages:read",
                "messages:execute",
                "operations:create",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            1,
        )
        .unwrap();
    f.app.enable_api(true);
    let router = werc_http_api::router(f.app.clone());
    let request = |account: &str, message: Value| {
        let req = Request::post("/api/v1/messages/send/quote")
            .header("authorization", format!("Bearer {}", token.secret))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"account_id":account,"message":message}).to_string(),
            ))
            .unwrap();
        let router = router.clone();
        async move {
            let response = router.oneshot(req).await.unwrap();
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&body).unwrap())
        }
    };
    let quote_xml = "<msg><appmsg><type>57</type><title>owned card</title><refermsg><type>1</type><svrid>9007199254741999</svrid><fromusr>owned-group@chatroom</fromusr><chatusr>group-member</chatusr><content>exact group text</content></refermsg></appmsg></msg>";
    let private_quote_xml = "<msg><appmsg><type>57</type><title>owned private quote card</title><refermsg><type>1</type><svrid>9007199254741997</svrid><fromusr>owned-friend</fromusr><chatusr>owned-friend</chatusr><content>exact private text</content></refermsg></appmsg></msg>";
    let share_xml = "<msg><appmsg><type>4</type><title>Test video share</title><url>https://example.test/video</url><sourcedisplayname>Test video app</sourcedisplayname></appmsg></msg>";
    let link_xml = "<msg><appmsg><type>5</type><title>Test link</title><url>https://example.test/page</url></appmsg></msg>";
    let file_xml = "<msg><appmsg><type>6</type><title>Test file.txt</title></appmsg></msg>";
    let observe = |sequence: u64,
                   server_id: &str,
                   target: &str,
                   outgoing: bool,
                   message_type: u32,
                   app: Option<(&str, u64)>| {
        let metadata = app
            .map(|(xml, _)| xml.into())
            .or_else(|| (message_type != 1).then(|| "<owned/>".into()));
        if !outgoing && server_id != "0" && (target == group || message_type == 49) {
            let message_type = app.map_or(u64::from(message_type), |(_, stored_type)| stored_type);
            f.reader
                .quote_source_rows
                .lock()
                .unwrap()
                .entry(target.into())
                .or_default()
                .push(LiveMessage {
                    local_id: sequence.to_string(),
                    server_id: Some(server_id.into()),
                    timestamp: 1_700_000_000,
                    message_type: message_type.to_string(),
                    text: (message_type == 1).then(|| "quoted-literal:\nexact group text".into()),
                    metadata: metadata.clone(),
                    sender_username: Some(
                        if target == group {
                            "group-member"
                        } else {
                            target
                        }
                        .into(),
                    ),
                    at_user_list: None,
                    content_status: "text".into(),
                });
        }
        *f.reader.quote_observation.lock().unwrap() = Some((
            ReceivedRoute {
                sender: if outgoing { "owned" } else { target }.into(),
                receiver: if outgoing { target } else { "owned" }.into(),
                conversation: target.into(),
            },
            ReceivedText {
                sequence,
                native_message_id: server_id.into(),
                message_type,
                text: if message_type != 1 {
                    String::new()
                } else if target == group {
                    "group-member:\nquoted-literal:\nexact group text".into()
                } else {
                    "quoted-literal:\nexact private text".into()
                },
                metadata,
            },
        ));
        f.app.receive_once_local(&f.account).unwrap();
        f.app
            .received_texts_local(&f.account, -1, 100)
            .unwrap()
            .last()
            .unwrap()
            .position
    };
    let private_pos = observe(1, "9007199254741997", private, false, 1, None);
    let identical_newer = observe(2, "9007199254741998", private, false, 1, None);
    let group_pos = observe(3, "9007199254741999", group, false, 1, None);
    let zero_id = observe(4, "0", group, false, 1, None);
    let media = observe(5, "9007199254742001", group, false, 3, None);
    let outgoing = observe(6, "9007199254742002", group, true, 1, None);
    let emoticon = observe(7, "9007199254742003", group, false, 47, None);
    let quote_card = observe(
        8,
        "9007199254742004",
        group,
        false,
        49,
        Some((quote_xml, QUOTE_CARD_TYPE)),
    );
    let share_type = quote_app_message_type(4).unwrap();
    let share = observe(
        9,
        "9007199254742005",
        group,
        false,
        49,
        Some((share_xml, share_type)),
    );
    // Some live database rows expose only type 49 and carry the subtype in XML.
    let link = observe(
        10,
        "9007199254742006",
        group,
        false,
        49,
        Some((link_xml, 49)),
    );
    let private_link = observe(
        11,
        "9007199254742007",
        private,
        false,
        49,
        Some((link_xml, 49)),
    );
    let wrong_subtype = observe(
        12,
        "9007199254742008",
        group,
        false,
        49,
        Some((share_xml, quote_app_message_type(5).unwrap())),
    );
    let unsupported = observe(
        13,
        "9007199254742009",
        group,
        false,
        49,
        Some((file_xml, 49)),
    );
    let private_card_server = "9007199254742010";
    let private_card = observe(
        14,
        private_card_server,
        private,
        false,
        49,
        Some((private_quote_xml, 49)),
    );
    let msg = |target: &str, position, key: &str| json!({"username":target,"position":position,"text":"owned reply","idempotency_key":key});
    let key = "owned-observed-quote-private";
    let (status, response) = request(&f.account, msg(private, private_pos, key)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let private_id = response["data"]["metadata"]["id"].as_str().unwrap();
    let (_, repeated) = request(&f.account, msg(private, private_pos, key)).await;
    assert_eq!(repeated["data"]["metadata"]["id"], private_id);
    let (_, conflict) = request(&f.account, msg(private, identical_newer, key)).await;
    assert_eq!(
        conflict["error"]["code"], "IDEMPOTENCY_CONFLICT",
        "{conflict}"
    );
    let mut group_request = msg(group, group_pos, "owned-observed-quote-group");
    group_request["server_id"] = json!("9007199254741999");
    // Keep the sender inside its native call, with the send lock held. An
    // independently authenticated HTTP draft must still be accepted.
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *f.reader.quote_submit_pause.lock().unwrap() = Some((entered_tx, resume_rx));
    let app = f.app.clone();
    let account = f.account.clone();
    let private_to_send = private_id.to_owned();
    let sender = std::thread::spawn(move || app.execute_send_local(&account, &private_to_send));
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let (status, response) = request(&f.account, group_request.clone()).await;
    resume_tx.send(()).unwrap();
    assert_eq!(sender.join().unwrap().unwrap().state, SendState::Unknown);
    assert_eq!(status, StatusCode::OK, "{response}");
    let group_id = response["data"]["metadata"]["id"].as_str().unwrap();
    for (id, body) in [
        (private_id, "quoted-literal:\nexact private text"),
        (group_id, "quoted-literal:\nexact group text"),
    ] {
        let preview = f.app.send_preview_local(&f.account, id).unwrap();
        assert_eq!(preview.payload.quote.as_ref().unwrap().text, body);
    }
    for (target, position, status, code) in [
        (
            private,
            group_pos,
            StatusCode::CONFLICT,
            "QUOTE_SOURCE_IDENTITY_MISMATCH",
        ),
        (
            group,
            zero_id,
            StatusCode::CONFLICT,
            "QUOTE_SOURCE_IDENTITY_MISMATCH",
        ),
        (
            group,
            outgoing,
            StatusCode::CONFLICT,
            "QUOTE_SOURCE_IDENTITY_MISMATCH",
        ),
        (
            group,
            unsupported,
            StatusCode::UNPROCESSABLE_ENTITY,
            "QUOTE_SOURCE_TYPE_UNSUPPORTED",
        ),
        (
            private,
            private_link,
            StatusCode::UNPROCESSABLE_ENTITY,
            "QUOTE_SOURCE_TYPE_UNSUPPORTED",
        ),
        (group, share, StatusCode::BAD_REQUEST, "INVALID_ARGUMENT"),
        (
            group,
            private_card + 1,
            StatusCode::NOT_FOUND,
            "QUOTE_SOURCE_NOT_FOUND",
        ),
    ] {
        let (actual_status, invalid) = request(
            &f.account,
            msg(target, position, "owned-observed-quote-invalid"),
        )
        .await;
        assert_eq!(actual_status, status, "{invalid}");
        assert_eq!(invalid["error"]["code"], code, "{invalid}");
    }
    group_request["selection"] = json!({"view_id":"unused","local_id":"unused"});
    let (_, both) = request(&f.account, group_request).await;
    assert_eq!(both["error"]["code"], "INVALID_ARGUMENT", "{both}");
    let mut incorrect_id = msg(group, group_pos, "owned-observed-quote-invalid");
    incorrect_id["server_id"] = json!("9007199254741998");
    let (_, invalid) = request(&f.account, incorrect_id).await;
    assert_eq!(invalid["error"]["code"], "QUOTE_SOURCE_IDENTITY_MISMATCH");
    let mut wrong_card = msg(group, wrong_subtype, "owned-observed-quote-wrong-card");
    wrong_card["server_id"] = json!("9007199254742008");
    let (status, invalid) = request(&f.account, wrong_card).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(invalid["error"]["code"], "QUOTE_SOURCE_IDENTITY_MISMATCH");
    let (status, _) = request(
        "wrong-account",
        msg(group, group_pos, "owned-observed-quote-invalid"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, response) = request(
        &f.account,
        msg(
            "different@chatroom",
            group_pos,
            "owned-observed-quote-invalid",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(response["error"]["code"], "QUOTE_SOURCE_IDENTITY_MISMATCH");
    assert_eq!(
        f.app
            .execute_send_local(&f.account, group_id)
            .unwrap()
            .state,
        SendState::Unknown
    );
    let lookup = f
        .app
        .locate_received_message_local(&f.account, group, "9007199254742004")
        .unwrap();
    assert_eq!(lookup.position, quote_card);
    assert_eq!(lookup.payload.account_id, f.account);
    assert_eq!(lookup.payload.route.as_ref().unwrap().conversation, group);
    assert_eq!(lookup.message_type, 49);
    assert_eq!(lookup.app_subtype, Some(57));
    assert_eq!(lookup.payload.message.native_message_id, "9007199254742004");
    assert_eq!(
        lookup.quote.as_ref().unwrap().target.server_id.as_deref(),
        Some("9007199254741999")
    );
    for (position, server, native_type) in [
        (media, "9007199254742001", 3),
        (emoticon, "9007199254742003", 47),
        (quote_card, "9007199254742004", QUOTE_CARD_TYPE),
        (share, "9007199254742005", share_type),
        (link, "9007199254742006", quote_app_message_type(5).unwrap()),
    ] {
        let mut input = msg(group, position, &format!("owned-observed-quote-{position}"));
        input["server_id"] = json!(server);
        let (status, response) = request(&f.account, input).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["data"]["state"], "queued");
        let id = response["data"]["metadata"]["id"].as_str().unwrap();
        let preview = f.app.send_preview_local(&f.account, id).unwrap();
        assert_eq!(
            preview.payload.quote.as_ref().unwrap().native_type,
            native_type
        );
        assert_eq!(
            f.app.execute_send_local(&f.account, id).unwrap().state,
            SendState::Unknown
        );
    }
    let observed = f
        .app
        .locate_received_message_local(&f.account, private, private_card_server)
        .unwrap();
    assert_eq!(observed.position, private_card);
    assert_eq!(
        observed.payload.message.native_message_id,
        private_card_server
    );
    assert_eq!(observed.app_subtype, Some(57));
    let nested_id = observed
        .quote
        .as_ref()
        .unwrap()
        .target
        .server_id
        .as_deref()
        .unwrap();
    assert_eq!(nested_id, "9007199254741997");

    let private_request = |target, position, server_id: &str| {
        let mut input = msg(target, position, "owned-observed-private-card");
        input["server_id"] = json!(server_id);
        input
    };
    let before_rejections = f.repo.sends(&f.account).unwrap().len();
    for (input, expected, code) in [
        (
            private_request(group, private_card, private_card_server),
            StatusCode::CONFLICT,
            "QUOTE_SOURCE_IDENTITY_MISMATCH",
        ),
        (
            private_request(private, private_pos, private_card_server),
            StatusCode::CONFLICT,
            "QUOTE_SOURCE_IDENTITY_MISMATCH",
        ),
        (
            private_request(private, private_card + 1, private_card_server),
            StatusCode::NOT_FOUND,
            "QUOTE_SOURCE_NOT_FOUND",
        ),
        (
            private_request(private, private_card, "9007199254742011"),
            StatusCode::CONFLICT,
            "QUOTE_SOURCE_IDENTITY_MISMATCH",
        ),
        (
            private_request(private, private_card, nested_id),
            StatusCode::CONFLICT,
            "QUOTE_SOURCE_IDENTITY_MISMATCH",
        ),
        (
            msg(private, private_card, "owned-observed-private-card"),
            StatusCode::BAD_REQUEST,
            "INVALID_ARGUMENT",
        ),
    ] {
        let (status, response) = request(&f.account, input).await;
        assert_eq!(status, expected, "{response}");
        assert_eq!(response["error"]["code"], code);
    }
    assert_eq!(f.repo.sends(&f.account).unwrap().len(), before_rejections);

    let input = private_request(private, private_card, private_card_server);
    let (status, result) = request(&f.account, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["state"], "queued");
    let id = result["data"]["metadata"]["id"].as_str().unwrap();
    let preview = f.app.send_preview_local(&f.account, id).unwrap();
    let source = preview.payload.quote.as_ref().unwrap();
    assert_eq!(source.position, Some(private_card));
    assert_eq!(source.native_type, QUOTE_CARD_TYPE);
    assert_eq!(source.server_id, private_card_server);
    let (_, replay) = request(&f.account, input).await;
    assert_eq!(replay["data"]["metadata"]["id"], id);
    assert_eq!(
        f.app.execute_send_local(&f.account, id).unwrap().state,
        SendState::Unknown
    );

    let mut input = msg(group, media, "owned-observed-quote-duplicate");
    input["server_id"] = json!("9007199254742001");
    let first = request(&f.account, input.clone()).await.1;
    let id = first["data"]["metadata"]["id"].as_str().unwrap();
    {
        let mut by_conversation = f.reader.quote_source_rows.lock().unwrap();
        let rows = by_conversation.get_mut(group).unwrap();
        let mut duplicate = rows
            .iter()
            .find(|r| r.server_id.as_deref() == Some("9007199254742001"))
            .unwrap()
            .clone();
        duplicate.local_id = "55".into();
        rows.push(duplicate);
    }
    let sends = f.repo.sends(&f.account).unwrap().len();
    input["idempotency_key"] = json!("owned-observed-quote-new-duplicate");
    let (status, response) = request(&f.account, input).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(response["error"]["code"], "QUOTE_SOURCE_CONFLICT");
    assert_eq!(f.repo.sends(&f.account).unwrap().len(), sends);
    assert_eq!(
        f.app.execute_send_local(&f.account, id).err().unwrap().code,
        "QUOTE_SOURCE_CONFLICT"
    );
    assert_eq!(
        *f.reader.quote_source_ids.lock().unwrap(),
        [
            "9007199254741997",
            "9007199254741999",
            "9007199254742001",
            "9007199254742003",
            "9007199254742004",
            "9007199254742005",
            "9007199254742006",
            private_card_server
        ]
    );
    assert_eq!(f.reader.plain_send_calls.load(Ordering::SeqCst), 0);
    f.reader.context.lock().unwrap().identity_verified = false;
    let retry = private_request(private, private_card, private_card_server);
    let (status, replay) = request(&f.account, retry.clone()).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["data"]["state"], "unknown");
    assert_eq!(
        replay["data"]["metadata"]["id"],
        result["data"]["metadata"]["id"]
    );
    let mut bad_id = retry.clone();
    bad_id["server_id"] = json!(nested_id);
    let (_, invalid) = request(&f.account, bad_id).await;
    assert_eq!(invalid["error"]["code"], "QUOTE_SOURCE_IDENTITY_MISMATCH");
    let mut fresh = retry;
    fresh["idempotency_key"] = json!("owned-observed-quote-offline");
    let (_, unavailable) = request(&f.account, fresh).await;
    assert_eq!(
        unavailable["error"]["code"], "IDENTITY_UNVERIFIED",
        "{unavailable}"
    );
    f.reader.context.lock().unwrap().identity_verified = true;
    f.reader.context.lock().unwrap().sender_id = "different-login".into();
    let (_, invalid) = request(
        &f.account,
        msg(group, group_pos, "owned-observed-quote-invalid"),
    )
    .await;
    assert_eq!(
        invalid["error"]["code"], "QUOTE_SOURCE_IDENTITY_MISMATCH",
        "{invalid}"
    );
}
