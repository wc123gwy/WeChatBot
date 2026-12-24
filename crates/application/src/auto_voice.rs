//! Automatic caching of received voices. Most observations arrive without
//! inline audio; this worker runs the same exact-ID read as the manual button
//! so preview, transcription and the Bot API work without a click.
use crate::Application;
use std::collections::VecDeque;
use werc_domain::{AppError, AppResult};

/// Voice cache entries live for 24 hours, so older observations are left to
/// the manual button instead of being fetched again.
const RETAIN_SECONDS: i64 = 24 * 60 * 60;
/// WeChat writes the message row and the audio shortly after the native event.
/// Retry quickly at first, then back off while waiting for WeChat's download.
const RETRY_SECONDS: [i64; 11] = [1, 2, 3, 5, 10, 20, 45, 120, 300, 900, 1800];
const RETRY_MAX_SECONDS: i64 = 3600;
/// Early misses are expected. Record a diagnostic once if they persist.
const REPORT_ATTEMPT: usize = 6;

struct PendingVoice {
    position: i64,
    observed_at: i64,
    attempts: usize,
    retry_at: i64,
}

/// Rebuilt from the latest observations after a restart; nothing is persisted.
#[derive(Default)]
pub(crate) struct AutoVoiceQueue {
    account: String,
    scanned: Option<i64>,
    pending: VecDeque<PendingVoice>,
}

impl Application {
    /// Cache at most one received voice. Returns true when a voice was saved.
    pub fn step_auto_voice_local(&self, account: &str) -> AppResult<bool> {
        let Ok(mut queue) = self.auto_voice.try_lock() else {
            return Ok(false);
        };
        if queue.account != account {
            *queue = AutoVoiceQueue {
                account: account.into(),
                ..Default::default()
            };
        }
        self.scan_received_voices(account, &mut queue)?;
        let now = chrono::Utc::now().timestamp();
        queue
            .pending
            .retain(|voice| now - voice.observed_at < RETAIN_SECONDS);
        let Some(index) = queue.pending.iter().position(|v| v.retry_at <= now) else {
            return Ok(false);
        };
        // Disconnected or foreground work in progress: keep the item without
        // consuming an attempt.
        if self.checked_send_context(account, "filehelper").is_err()
            || self.history_guard.try_lock().is_err()
        {
            return Ok(false);
        }
        let position = queue.pending[index].position;
        let request_id = uuid::Uuid::new_v4().to_string();
        let Err(error) = self.receive_voice_local(account, position, &request_id) else {
            queue.pending.remove(index);
            return Ok(true);
        };
        self.defer_received_voice(&mut queue, index, error)
    }

    fn defer_received_voice(
        &self,
        queue: &mut AutoVoiceQueue,
        index: usize,
        error: AppError,
    ) -> AppResult<bool> {
        let now = chrono::Utc::now().timestamp();
        match error.code.as_str() {
            "BUSY" | "RECEIVED_MEDIA_BUSY" => {
                queue.pending[index].retry_at = now + 1;
                Ok(false)
            }
            // The original message cannot be matched; retrying cannot help.
            "LIVE_VOICE_ANCHOR_INVALID"
            | "LIVE_VOICE_AMBIGUOUS"
            | "RECEIVED_MEDIA_INVALID"
            | "RECEIVED_MEDIA_NOT_FOUND" => {
                queue.pending.remove(index);
                Err(error)
            }
            _ => {
                let voice = &mut queue.pending[index];
                voice.retry_at = now
                    + RETRY_SECONDS
                        .get(voice.attempts)
                        .copied()
                        .unwrap_or(RETRY_MAX_SECONDS);
                voice.attempts += 1;
                if voice.attempts == REPORT_ATTEMPT {
                    Err(error)
                } else {
                    Ok(false)
                }
            }
        }
    }

    fn scan_received_voices(&self, account: &str, queue: &mut AutoVoiceQueue) -> AppResult<()> {
        // -1 selects the latest page, so a long history is not replayed.
        let after = queue.scanned.unwrap_or(-1);
        let rows = self.repository.received_texts(account, after, 100)?;
        let now = chrono::Utc::now().timestamp();
        for (position, record) in rows {
            queue.scanned = Some(position);
            // One unreadable record must not block later voices.
            let Ok(payload) = self.decrypt_received_text(account, record) else {
                continue;
            };
            if payload.message.message_type != 34 {
                continue;
            }
            let observed_at = chrono::DateTime::parse_from_rfc3339(&payload.observed_at)
                .map_or(now, |time| time.timestamp());
            if now - observed_at >= RETAIN_SECONDS
                || matches!(self.cached_voice_file(account, &payload.id), Ok(Some(_)))
            {
                continue;
            }
            queue.pending.push_back(PendingVoice {
                position,
                observed_at,
                attempts: 0,
                retry_at: 0,
            });
        }
        queue.scanned.get_or_insert(0);
        Ok(())
    }
}
