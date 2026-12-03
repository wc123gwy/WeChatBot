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
use werc_domain::{
    live::{LiveConversationSelection, LiveMessageQuery, is_group_account},
    receive::{ReceivedRoute, ReceivedText, author_username},
};

impl Application {
    pub(crate) fn received_group_author(
        &self,
        account: &str,
        login: &str,
        route: Option<&ReceivedRoute>,
        message: &ReceivedText,
    ) -> Option<String> {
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
            .filter(|id| *id != 0 && id.to_string() == message.native_message_id)?
            as i64;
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

    fn group_database_author(
        &self,
        account: &str,
        login: &str,
        selection: &LiveConversationSelection,
        kind: u32,
        sources: &[BoundSource],
        cancel: &AtomicBool,
    ) -> Option<String> {
        let query = selection.query.as_ref()?;
        let keys = self.live_keys_local(account).ok()?;
        let mut author = None::<String>;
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
                if !query.matches(row)
                    || row.message_type.parse::<u64>().ok()? as u32 != kind
                    || author.as_deref().is_some_and(|previous| previous != id)
                {
                    return None;
                }
                author.get_or_insert_with(|| id.to_owned());
            }
        }
        author
    }
}
