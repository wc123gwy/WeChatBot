//! Quote sources are resolved from an authenticated view or an authenticated receive record.
use crate::{Application, conversation_media::ConversationMediaSelection};
use sha2::{Digest, Sha256};
use werc_domain::{
    AppError, AppResult, Principal,
    live::{LiveConversationSelection, LiveMessageQuery, is_group_account, is_private_account},
    message_card::app_subtype,
    outbox::*,
};
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientQuote {
    pub username: String,
    pub server_id: Option<String>,
    pub selection: Option<ConversationMediaSelection>,
    pub position: Option<i64>,
    pub text: String,
    pub idempotency_key: String,
}
impl Application {
    pub fn create_quote_send(
        &self,
        p: &Principal,
        account: &str,
        input: &ClientQuote,
    ) -> AppResult<SendStatus> {
        p.require("messages:send")?;
        p.require("messages:read")?;
        p.require("operations:create")?;
        p.require_account(account)?;
        if let (None, Some(position)) = (&input.selection, input.position) {
            return self.create_observed_quote_send(p, account, input, position);
        }
        let (Some(selection), Some(server_id), None) =
            (&input.selection, &input.server_id, input.position)
        else {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "请选择 position 或 selection；selection 需要 server_id",
            ));
        };
        if let Some(existing) = self.retry_client_send(
            p,
            account,
            &input.username,
            &input.idempotency_key,
            crate::outbox::ClientContent::Quote(&input.text, server_id),
        )? {
            return Ok(existing);
        }
        self.prepare_client_target_if_needed(p, account, &input.username)?;
        let draft = self.prepare_quote_send(
            &p.id,
            account,
            selection,
            &input.text,
            &input.idempotency_key,
            Some((&input.username, server_id)),
        )?;
        self.finish_client_send(p, draft)
    }
    fn create_observed_quote_send(
        &self,
        p: &Principal,
        account: &str,
        input: &ClientQuote,
        position: i64,
    ) -> AppResult<SendStatus> {
        if position <= 0 {
            return Err(AppError::new("INVALID_ARGUMENT", "position 必须是正整数"));
        }
        validate_reply(&input.text, &input.idempotency_key)?;
        let row = self
            .received_texts_local(account, position - 1, 1)?
            .into_iter()
            .find(|row| row.position == position)
            .ok_or_else(source_not_found)?;
        let payload = &row.payload;
        let route = payload
            .route
            .as_ref()
            .ok_or_else(source_identity_mismatch)?;
        let server_id = &payload.message.native_message_id;
        if payload.account_id != account
            || !route.valid_for(&payload.sender_id)
            || route.sender == payload.sender_id
            || route.receiver != payload.sender_id
            || route.conversation != input.username
            || payload.target_id != input.username
            || input.server_id.as_ref().is_some_and(|id| id != server_id)
        {
            return Err(source_identity_mismatch());
        }
        let group = is_group_account(&route.conversation);
        let unsupported = || {
            AppError::new(
                "QUOTE_SOURCE_TYPE_UNSUPPORTED",
                "支持普通文字、私聊引用卡片，以及群聊的图片、自定义表情、引用、应用分享和链接卡片",
            )
        };
        let (native_type, original) = match (group, row.message_type, row.app_subtype) {
            (_, 1, _) => (
                1,
                observed_quote_body(&route.conversation, &payload.message.text),
            ),
            (false, 49, Some(57)) if is_private_account(&route.conversation) => {
                (QUOTE_CARD_TYPE, "")
            }
            (true, kind @ (3 | 47), _) => (u64::from(kind), ""),
            (true, 49, Some(subtype)) => {
                (quote_app_message_type(subtype).ok_or_else(unsupported)?, "")
            }
            _ => return Err(unsupported()),
        };
        if native_type != 1 && input.server_id.is_none() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "非文字来源需要完整的 server_id 字符串",
            ));
        }
        let mut source = make_source(server_id, original);
        source.native_type = native_type;
        source.position = (group || native_type == QUOTE_CARD_TYPE).then_some(position);
        if !source.valid() {
            return Err(source_identity_mismatch());
        }
        if let Some(existing) = self.retry_client_send(
            p,
            account,
            &input.username,
            &input.idempotency_key,
            crate::outbox::ClientContent::Quote(&input.text, &source.server_id),
        )? {
            return Ok(existing);
        }
        let login = self.checked_send_context(account, "filehelper")?;
        if login.0.sender_id != payload.sender_id {
            return Err(source_identity_mismatch());
        }
        if source.position.is_some() {
            self.verify_observed_quote_source(
                account,
                &input.username,
                &source,
                &login.0.sender_id,
            )?;
        }
        self.prepare_client_target_if_needed(p, account, &input.username)?;
        let (context, revision) = self.checked_send_context(account, &input.username)?;
        // A native recipient lease has its own epoch. Compare the login
        // context with another read for the same built-in target.
        if context.sender_id != payload.sender_id
            || revision != login.1
            || self.checked_send_context(account, "filehelper")? != login
        {
            return Err(source_identity_mismatch());
        }
        // Draft insertion binds the connection revision and idempotency key in
        // the repository transaction. Only native execution must be serialized.
        let draft = self.persist_send(
            &p.id,
            account,
            &input.idempotency_key,
            revision,
            quote_payload(context, &input.text, source),
        )?;
        self.finish_client_send(p, draft)
    }

    pub(crate) fn verify_observed_quote_source(
        &self,
        account: &str,
        conversation: &str,
        source: &QuoteSource,
        login: &str,
    ) -> AppResult<()> {
        let unverified = || {
            AppError::new(
                "QUOTE_SOURCE_UNVERIFIED",
                "当前账号的消息来源尚未准备好，无法核验引用",
            )
        };
        let id = source
            .server_id
            .parse::<u64>()
            .map_err(|_| source_identity_mismatch())?;
        let mut query = LiveMessageQuery::default();
        query.server_id = Some((id as i64).to_string());
        let selection = LiveConversationSelection {
            username: conversation.into(),
            before: None,
            include_anchor: false,
            newer_context: false,
            query: Some(query.clone()),
        };
        let lease = self.source_lease(&format!("quote-{}", uuid::Uuid::new_v4()))?;
        let _history = self.history_guard.read(|| lease.check())?;
        let context = self.checked_send_context(account, "filehelper")?;
        if context.0.sender_id != login {
            return Err(source_identity_mismatch());
        }
        let sources = self
            .selected_automatic_sources_local(account)
            .map_err(|e| match e.code.as_str() {
                "SOURCE_NOT_FOUND" | "SOURCE_SELECTION_REQUIRED" | "LIVE_QUERY_UNAVAILABLE" => {
                    unverified()
                }
                _ => e,
            })?;
        if sources.databases.is_empty() {
            return Err(unverified());
        }
        let keys = self.live_keys_local(account).map_err(|e| {
            if e.code == "KEY_REQUIRED" {
                unverified()
            } else {
                e
            }
        })?;
        let mut found = None;
        for database in sources.databases {
            lease.check()?;
            let (binding, salt, fingerprint) =
                self.live_read_binding(account, &database)
                    .map_err(|e| match e.code.as_str() {
                        "SOURCE_CONFLICT" | "SOURCE_NOT_FOUND" => unverified(),
                        _ => e,
                    })?;
            let key = crate::keyring::key_for(&keys, &salt).map_err(|_| unverified())?;
            let window = match self.provider.read_live_conversation(
                account,
                &database,
                &key,
                &fingerprint,
                &selection,
                &lease.cancel,
            ) {
                Ok(window) => window,
                Err(e) if e.code == "LIVE_CONVERSATION_NOT_IN_SOURCE" => continue,
                Err(e) => return Err(e),
            };
            lease.check()?;
            if self.live_read_binding(account, &database)?.0 != binding {
                return Err(source_identity_mismatch());
            }
            if window.has_older
                || window.rows.len() > 1
                || (!window.rows.is_empty() && found.is_some())
            {
                return Err(AppError::new(
                    "QUOTE_SOURCE_CONFLICT",
                    "目标会话有多个相同服务器 ID 的原消息",
                ));
            }
            found = found.or_else(|| window.rows.into_iter().next());
        }
        let row = found.ok_or_else(source_not_found)?;
        let kind = row
            .message_type
            .parse::<u64>()
            .map_err(|_| source_identity_mismatch())?;
        let kind = if kind == 49 {
            let subtype = row
                .metadata_body()
                .and_then(|xml| app_subtype(kind, xml).ok().flatten());
            subtype.map_or(kind, |subtype| (u64::from(subtype) << 32) | kind)
        } else {
            kind
        };
        if !query.matches(&row)
            || kind != source.native_type
            || row.sender_username.as_deref() == Some(login)
            || (!is_group_account(conversation)
                && row
                    .sender_username
                    .as_deref()
                    .is_some_and(|sender| sender != conversation))
            || (kind == 1
                && !row.text.as_deref().is_some_and(|text| {
                    text == source.text || observed_quote_body(conversation, text) == source.text
                }))
            || self.checked_send_context(account, "filehelper")? != context
        {
            return Err(source_identity_mismatch());
        }
        Ok(())
    }

    pub fn create_quote_send_local(
        &self,
        account: &str,
        selection: &ConversationMediaSelection,
        text: &str,
        key: &str,
    ) -> AppResult<SendStatus> {
        self.prepare_quote_send("desktop", account, selection, text, key, None)
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_quote_send(
        &self,
        creator: &str,
        account: &str,
        selection: &ConversationMediaSelection,
        text: &str,
        key: &str,
        expected: Option<(&str, &str)>,
    ) -> AppResult<SendStatus> {
        validate_reply(text, key)?;
        let _guard = self
            .send_guard
            .try_lock()
            .map_err(|_| AppError::new("BUSY", "发送任务正在处理"))?;
        self.with_conversation_message(account, selection, |selected| {
            let row = selected.row;
            if expected.is_some_and(|(target, server_id)| {
                selected.username.as_str() != target || row.server_id.as_deref() != Some(server_id)
            }) {
                return Err(AppError::new(
                    "QUOTE_SOURCE_INVALID",
                    "引用消息的会话或服务器标识与请求不符",
                ));
            }
            let source = make_source(
                row.server_id.as_deref().unwrap_or_default(),
                row.text.as_deref().unwrap_or_default(),
            );
            if !matches!(row.content_status.as_str(), "text" | "text_zstd")
                || row.message_type != "1"
                || !source.valid()
            {
                return Err(AppError::new(
                    "QUOTE_SOURCE_INVALID",
                    "请选择有服务端标识、正文完整的普通文字消息",
                ));
            }
            let (context, revision) = self.checked_send_context(account, &selected.username)?;
            self.persist_send(
                creator,
                account,
                key,
                revision,
                quote_payload(context, text, source),
            )
        })
    }
}

fn validate_reply(text: &str, key: &str) -> AppResult<()> {
    if !valid_send_text(text)
        || !(16..=128).contains(&key.len())
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(AppError::new(
            "INVALID_ARGUMENT",
            "需要1至10000个UTF-8字节的回复和16至128个可打印ASCII字符的幂等键",
        ));
    }
    Ok(())
}

fn source_not_found() -> AppError {
    AppError::new(
        "QUOTE_SOURCE_NOT_FOUND",
        "当前账号的目标会话中没有这条原消息",
    )
}

fn source_identity_mismatch() -> AppError {
    AppError::new(
        "QUOTE_SOURCE_IDENTITY_MISMATCH",
        "引用来源的账号、会话或消息身份与请求不符",
    )
}

fn observed_quote_body<'a>(conversation: &str, raw: &'a str) -> &'a str {
    // The receive hook preserves WeChat's group sender envelope; the native
    // quote descriptor exposes the body without it. Only normalize one outer
    // envelope on an authenticated incoming group event. This member field is
    // never used to resolve the message or as proof of its author's identity.
    if is_group_account(conversation) {
        if let Some((member, body)) = raw.split_once(":\n") {
            if !member.is_empty()
                && member.len() < 128
                && !member.ends_with("@chatroom")
                && member
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
            {
                return body;
            }
        }
    }
    raw
}

fn make_source(server_id: &str, original: &str) -> QuoteSource {
    QuoteSource {
        server_id: server_id.into(),
        text: original.into(),
        sha256: hex::encode(Sha256::digest(original.as_bytes())),
        position: None,
        native_type: 1,
    }
}

fn quote_payload(context: SendContext, text: &str, source: QuoteSource) -> TextSendPayload {
    TextSendPayload {
        moment: None,
        context,
        text: text.into(),
        quote: Some(source),
        mentions: Vec::new(),
        voice: None,
        image: None,
        file: None,
        video: None,
        emoticon: None,
    }
}
