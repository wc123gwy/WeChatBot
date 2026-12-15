//! On-demand recovery of a missing type-34 attachment. The UI selects only
//! a stored observation, never a conversation, filename or server ID.
use crate::Application;
use werc_domain::{
    AppError, AppResult,
    file::FileAsset,
    live::{LiveConversationSelection, LiveMessageQuery, LiveVoiceAnchor},
    receive::ReceivedTextPayload,
    received_media::ReceivedImageBinding,
};

fn stale() -> AppError {
    AppError::new("RECEIVE_CONTEXT_CHANGED", "账号或消息来源已变化，请重新连接后再试")
}

fn invalid() -> AppError {
    AppError::new("LIVE_VOICE_ANCHOR_INVALID", "无法核对这条语音的原始消息，请在微信中查看")
}

fn selection(item: &ReceivedTextPayload) -> AppResult<LiveConversationSelection> {
    match &item.route {
        Some(r) if r.valid_for(&item.sender_id) && r.conversation == item.target_id => {}
        None if item.target_id == "filehelper" => {}
        _ => return Err(invalid()),
    }
    let id = &item.message.native_message_id;
    // Preserve the full decimal ID, including values beyond JS safe integers.
    // The existing media reader only accepts positive signed server IDs.
    if !id.parse::<i64>().is_ok_and(|n| n > 0 && n.to_string() == *id) {
        return Err(invalid());
    }
    let mut query = LiveMessageQuery::default();
    query.server_id = Some(id.clone());
    let selected = LiveConversationSelection {
        username: item.target_id.clone(),
        before: None,
        include_anchor: false,
        newer_context: false,
        query: Some(query),
    };
    selected.valid().then_some(selected).ok_or_else(invalid)
}

impl Application {
    pub fn receive_voice_local(
        &self,
        account: &str,
        position: i64,
        request_id: &str,
    ) -> AppResult<FileAsset> {
        let _guard = self.received_media_guard.try_lock()
            .map_err(|_| AppError::new("RECEIVED_MEDIA_BUSY", "另一项媒体操作仍在进行"))?;
        let item = self.received_voice_observation(account, position)?;
        if let Some(asset) = self.cached_voice_file(account, &item.id)? {
            return Ok(asset);
        }
        let selected = selection(&item)?;
        let lease = self.source_lease(request_id)?;
        let _history = self.history_guard.read(|| lease.check())?;
        lease.check()?;
        let (context, revision) = self.checked_send_context(account, "filehelper")?;
        if context.sender_id != item.sender_id {
            return Err(stale());
        }
        let key_revision = self.repository.key_revision(account)?;
        let sources = self.enrolled_message_sources(account, &item.sender_id)?;
        if sources.is_empty() {
            return Err(AppError::new(
                "LIVE_VOICE_SOURCE_REQUIRED",
                "正在等待消息来源。请到“微信会话”点击“打开在线会话”，成功后回到“实时新消息”重试。",
            ));
        }
        let mut found = None;
        let keys = self.live_keys_local(account)?;
        for source in sources {
            lease.check()?;
            let (binding, salt, fingerprint) = self.live_read_binding(account, &source.database)?;
            if salt != source.salt || fingerprint != source.fingerprint {
                return Err(stale());
            }
            let key = crate::keyring::key_for(&keys, &salt)?;
            let window = match self.provider.read_live_conversation(
                account, &source.database, &key, &fingerprint, &selected, &lease.cancel,
            ) {
                Ok(window) => window,
                Err(e) if e.code == "LIVE_CONVERSATION_NOT_IN_SOURCE" => continue,
                Err(e) => return Err(e),
            };
            lease.check()?;
            drop(crate::live_view::encode_window(&window)?);
            if self.live_read_binding(account, &source.database)?.0 != binding {
                return Err(stale());
            }
            if window.has_older || window.rows.len() > 1 || (found.is_some() && !window.rows.is_empty()) {
                return Err(AppError::new("LIVE_VOICE_AMBIGUOUS", "多条记录匹配该语音，未读取音频"));
            }
            if let Some(row) = window.rows.first() {
                if row.server_id.as_ref() != Some(&item.message.native_message_id)
                    || row.message_type.parse::<i64>().map_or(true, |t| t & 0xffffffff != 34)
                    || item.group_author_id.as_ref().is_some_and(|a| row.sender_username.as_ref() != Some(a))
                {
                    return Err(invalid());
                }
                // observed_at is the local receive time, not the media timestamp.
                let anchor = LiveVoiceAnchor {
                    username: Some(selected.username.clone()),
                    server_id: item.message.native_message_id.clone(),
                    timestamp: row.timestamp,
                };
                anchor.server_key().ok_or_else(invalid)?;
                found = Some((source, binding, anchor));
            }
        }
        drop(keys);
        let (source, binding, anchor) = found.ok_or_else(|| AppError::new(
            "LIVE_VOICE_MESSAGE_PENDING", "当前消息来源还没有这条语音记录，请在电脑微信打开该会话，稍后重试。",
        ))?;
        lease.check()?;
        let silk = self.provider.read_live_voice(
            account, &source.database, &source.fingerprint, &anchor, &lease.cancel,
        )?.ok_or_else(|| AppError::new(
            "LIVE_VOICE_NOT_CACHED", "电脑微信尚未缓存音频，请先在电脑微信播放这条语音，再重试。",
        ))?;
        lease.check()?;
        werc_domain::voice::silk_duration(&silk)?;
        drop(self.provider.decode_received_voice(&silk)?);
        let file = self.encrypt_file_local(account, "received-voice.silk", silk.to_vec())?;
        let proof = self.send_digest(
            account,
            "received-voice-link",
            &(&item.id, &file.asset.id, &file.asset.sha256),
        )?;
        if self.live_read_binding(account, &source.database)?.0 != binding
            || self.checked_send_context(account, "filehelper")? != (context, revision)
        {
            return Err(stale());
        }
        lease.check()?;
        self.repository.save_received_voice(
            &file,
            &ReceivedImageBinding {
                observation_id: &item.id,
                connection_revision: revision,
                proof: &proof,
            },
            key_revision,
        )?;
        Ok(file.asset)
    }
}
