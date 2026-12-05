//! Groups in the receive envelope have no member identity. Resolve only an
//! exact observed ID in the account's authenticated message databases.
use crate::{Application, backfill::BoundSource};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
type GroupIdentity = (String, Option<Vec<String>>);

use werc_domain::{
    live::{LiveConversationSelection, LiveMessageQuery, is_group_account},
    receive::{ReceivedRoute, ReceivedText, author_username},
};

pub(crate) fn group_author_candidate<'a>(
    login: &str,
    route: Option<&'a ReceivedRoute>,
    message: &ReceivedText,
) -> Option<(&'a ReceivedRoute, i64)> {
    let route = route.filter(|r| {
        r.valid_for(login) && r.receiver == login && is_group_account(&r.conversation)
    })?;
    if !matches!(
        message.message_type,
        1 | 3 | 34 | 42 | 43 | 47 | 48 | 49 | 50 | 62
    ) {
        return None;
    }
    // The native event supplies the uint64 bit pattern; SQLite uses signed i64.
    let id = message
        .native_message_id
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0 && id.to_string() == message.native_message_id)? as i64;
    Some((route, id))
}

impl Application {
    fn received_group_author(
        &self,
        account: &str,
        login: &str,
        route: Option<&ReceivedRoute>,
        message: &ReceivedText,
    ) -> Option<GroupIdentity> {
        let (route, id) = group_author_candidate(login, route, message)?;
        let sources = self.enrolled_message_sources(account, login).ok()?;
        if sources.is_empty() {
            return None;
        }
        // Never wait behind foreground reads or let an author read stall the
        // authenticated receive queue for the SQLCipher worker's full timeout.
        let _history = self.history_guard.try_lock().ok()?;
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let (done, wait) = mpsc::channel();
            let deadline_cancel = &cancel;
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    if wait.recv_timeout(Duration::from_millis(650)).is_err() {
                        deadline_cancel.store(true, Ordering::Relaxed);
                    }
                })
                .ok()?;
            let mut query = LiveMessageQuery::default();
            query.server_id = Some(id.to_string());
            let selection = LiveConversationSelection {
                username: route.conversation.clone(),
                before: None,
                include_anchor: false,
                newer_context: false,
                query: Some(query),
            };
            let found = self.group_database_author(
                account,
                login,
                &selection,
                message.message_type,
                &sources,
                &cancel,
            );
            let _ = done.send(());
            found.filter(|_| !cancel.load(Ordering::Relaxed))
        })
    }

    /// Runs outside the native receive/ACK loop. The queue is scheduled in the same
    /// transaction as the observation and survives reconnects and process restarts.
    pub fn step_receive_author_local(&self, account: &str) -> werc_domain::AppResult<bool> {
        let now = chrono::Utc::now().timestamp();
        let Some((position, attempts)) = self.repository.next_receive_author(account, now)? else {
            return Ok(false);
        };
        let (context, revision) = self.checked_send_context(account, "filehelper")?;
        // Schedule from the end of the lookup so a slow shard does not make
        // this record immediately due again. Bound permanent misses as well.
        let defer = || {
            let retry_at = [2, 5, 15, 45, 120, 300]
                .get(attempts as usize)
                .map(|delay| chrono::Utc::now().timestamp() + delay);
            self.repository
                .finish_receive_author(account, position, revision, retry_at, None)
        };
        let encrypted = match self.repository.received_texts(account, position - 1, 1) {
            Ok(rows) => rows
                .into_iter()
                .find(|(p, _)| *p == position)
                .map(|(_, row)| row),
            Err(error) => {
                defer()?;
                return Err(error);
            }
        };
        let Some(encrypted) = encrypted else {
            self.repository
                .finish_receive_author(account, position, revision, None, None)?;
            return Ok(true);
        };
        let digest = encrypted.content_digest.clone();
        let mut payload = match self.decrypt_received_text(account, encrypted) {
            Ok(payload) => payload,
            Err(error) => {
                defer()?;
                return Err(error);
            }
        };
        if payload.sender_id != context.sender_id {
            defer()?;
            return Err(werc_domain::AppError::new(
                "RECEIVE_CONTEXT_CHANGED",
                "作者核验期间登录已变化",
            ));
        }
        let identity = self.received_group_author(
            account,
            &context.sender_id,
            payload.route.as_ref(),
            &payload.message,
        );
        if self.checked_send_context(account, "filehelper")? != (context, revision) {
            return Err(werc_domain::AppError::new(
                "RECEIVE_CONTEXT_CHANGED",
                "作者核验期间连接已变化",
            ));
        }
        if let Some((author, mentions)) = identity {
            payload.group_author_id = Some(author);
            payload.group_at_user_list = mentions;
            let protected = match self.encrypt_received_text(account, &payload, digest) {
                Ok(protected) => protected,
                Err(error) => {
                    defer()?;
                    return Err(error);
                }
            };
            self.repository.finish_receive_author(
                account,
                position,
                revision,
                None,
                Some(&protected),
            )?;
        } else {
            defer()?;
        }
        Ok(true)
    }

    fn group_database_author(
        &self,
        account: &str,
        login: &str,
        selection: &LiveConversationSelection,
        kind: u32,
        sources: &[BoundSource],
        cancel: &AtomicBool,
    ) -> Option<GroupIdentity> {
        let query = selection.query.as_ref()?;
        let keys = self.live_keys_local(account).ok()?;
        let mut identity = None::<GroupIdentity>;
        for source in sources {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let (binding, salt, fingerprint) =
                self.live_read_binding(account, &source.database).ok()?;
            if salt != source.salt || fingerprint != source.fingerprint {
                return None;
            }
            let key = crate::keyring::key_for(&keys, &salt).ok()?;
            let window = match self.provider.read_live_conversation(
                account,
                &source.database,
                &key,
                &fingerprint,
                selection,
                cancel,
            ) {
                Ok(window) => window,
                Err(error) if error.code == "LIVE_CONVERSATION_NOT_IN_SOURCE" => continue,
                Err(_) => return None,
            };
            crate::live_view::encode_window(&window).ok()?;
            if window.has_older
                || self.live_read_binding(account, &source.database).ok()?.0 != binding
            {
                return None;
            }
            for row in &window.rows {
                let id = row
                    .sender_username
                    .as_deref()
                    .filter(|id| *id != login && author_username(id))?;
                if !query.matches(row) || row.message_type.parse::<u64>().ok()? as u32 != kind {
                    return None;
                }
                let found = (id.to_owned(), row.at_user_list.clone());
                if identity.as_ref().is_some_and(|previous| *previous != found) {
                    return None;
                }
                identity.get_or_insert(found);
            }
        }
        identity
    }
}
