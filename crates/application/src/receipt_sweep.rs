//! Bounded receipt queries. Never renew approval or submit a second attempt.
use crate::Application;
use serde::Serialize;
use std::time::{Duration, Instant};
use werc_domain::{
    AppError, AppResult, Principal,
    outbox::{SendState, SendStatus},
};

const RECENT_LIMIT: usize = 512;
const RECENT_WINDOW: Duration = Duration::from_secs(60);

pub(crate) struct RecentReceipt {
    account: String,
    outbox_id: String,
    due: Instant,
    expires: Instant,
    retry_delay: Duration,
}

#[derive(Serialize)]
pub struct ReceiptSweep {
    pub next_cursor: Option<i64>,
    pub examined: usize,
    pub updated: usize,
    pub unresolved: usize,
    pub last_error_code: Option<String>,
}

impl Application {
    pub(crate) fn watch_recent_receipt(&self, account: &str, id: &str) {
        let now = Instant::now();
        if let Ok(mut recent) = self.recent_receipts.lock() {
            if recent.len() >= RECENT_LIMIT {
                recent.pop_front();
            }
            recent.push_back(RecentReceipt {
                account: account.into(),
                outbox_id: id.into(),
                due: now,
                expires: now + RECENT_WINDOW,
                retry_delay: Duration::from_millis(250),
            });
            self.receipt_ready.notify_one();
        }
    }

    pub async fn wait_for_recent_receipt(&self) {
        let next = self
            .recent_receipts
            .lock()
            .ok()
            .and_then(|recent| recent.iter().map(|query| query.due).min());
        if let Some(due) = next {
            let _ = tokio::time::timeout(
                due.saturating_duration_since(Instant::now()),
                self.receipt_ready.notified(),
            )
            .await;
        } else {
            self.receipt_ready.notified().await;
        }
    }

    /// Capture evidence for a new attempt before a reconnect discards the
    /// native session's receipt. The historical sweep does not block this path.
    pub fn reconcile_recent_receipt_local(&self) -> AppResult<bool> {
        let now = Instant::now();
        let Some(mut query) = ({
            let mut recent = self
                .recent_receipts
                .lock()
                .map_err(|_| AppError::internal())?;
            recent.retain(|query| query.expires > now);
            recent
                .iter()
                .position(|query| query.due <= now)
                .and_then(|i| recent.remove(i))
        }) else {
            return Ok(false);
        };
        let result = self.reconcile_send_local(&query.account, &query.outbox_id);
        let retry = match &result {
            Ok(status) => status.state == SendState::Unknown,
            Err(e) => !matches!(
                e.code.as_str(),
                "NOT_FOUND"
                    | "INVALID_TRANSITION"
                    | "CONNECTION_CHANGED"
                    | "RECEIPT_MISMATCH"
                    | "RECEIPT_AMBIGUOUS"
            ),
        };
        query.due = Instant::now() + query.retry_delay;
        if retry && query.due < query.expires {
            query.retry_delay = (query.retry_delay * 2).min(Duration::from_secs(8));
            let mut recent = self
                .recent_receipts
                .lock()
                .map_err(|_| AppError::internal())?;
            if recent.len() < RECENT_LIMIT {
                recent.push_back(query);
            }
        }
        result.map(|_| true)
    }

    pub fn reconcile_send(&self, p: &Principal, account: &str, id: &str) -> AppResult<SendStatus> {
        // A receipt query has no external send side effect, and can be requested by a read client.
        let status = self.send_status(p, account, id)?;
        if !matches!(status.state, SendState::Unknown | SendState::ServerAccepted) {
            return Ok(status);
        }
        self.reconcile_send_local(account, id)
    }

    pub fn reconcile_receipt_page_local(
        &self,
        account: &str,
        before: Option<i64>,
    ) -> AppResult<ReceiptSweep> {
        self.ensure_current_connection(account)?;
        // Give the sender another turn between native receipt queries.
        let page = self.repository.pending_receipt_page(account, before, 1)?;
        let mut progress = ReceiptSweep {
            next_cursor: page.next_cursor,
            examined: 0,
            updated: 0,
            unresolved: 0,
            last_error_code: None,
        };
        for previous in page.data {
            progress.examined += 1;
            match self.reconcile_send_local(account, &previous.metadata.id) {
                Ok(current) => {
                    if current.state != previous.state || current.evidence != previous.evidence {
                        progress.updated += 1;
                    }
                    if matches!(
                        current.state,
                        SendState::Unknown | SendState::ServerAccepted
                    ) {
                        progress.unresolved += 1;
                    }
                }
                Err(e) => {
                    progress.unresolved += 1;
                    progress.last_error_code = Some(e.code.clone());
                    if matches!(e.code.as_str(), "BUSY" | "NATIVE_DISCONNECTED") {
                        // Retry this page on the next pass, rather than skipping untouched tasks.
                        progress.next_cursor = before;
                        break;
                    }
                    if e.code == "CURRENT_CONNECTION_REQUIRED" {
                        return Err(e);
                    }
                }
            }
        }
        Ok(progress)
    }
}
