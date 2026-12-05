//! Observations from an authenticated native stream. These are not delivery
//! receipts and do not imply that disconnected intervals have been backfilled.
use crate::outbox::SendContext;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

#[derive(Clone, Serialize)]
pub struct ReceiveHealth {
    pub connected: bool,
    pub error_code: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivedText {
    pub sequence: u64,
    pub native_message_id: String,
    pub text: String,
    #[serde(default = "text_type", skip_serializing_if = "is_text_type")]
    pub message_type: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
}
fn text_type() -> u32 {
    1
}
fn is_text_type(v: &u32) -> bool {
    *v == 1
}
pub fn observed_type(v: u32) -> bool {
    matches!(
        v,
        1 | 3 | 34 | 37 | 42 | 43 | 47 | 48 | 49 | 50 | 62 | 10000 | 10002
    )
}
impl ReceivedText {
    pub fn valid_content(&self) -> bool {
        let content = if self.message_type == 1 {
            if self.metadata.is_some() {
                return false;
            }
            &self.text
        } else {
            if !self.text.is_empty() || !observed_type(self.message_type) {
                return false;
            }
            let Some(metadata) = &self.metadata else {
                return false;
            };
            metadata
        };
        !content.is_empty() && content.len() <= 16383 && !content.contains('\0')
    }
}
impl Drop for ReceivedText {
    fn drop(&mut self) {
        self.text.zeroize();
        self.metadata.zeroize();
        self.native_message_id.zeroize();
    }
}
pub struct ReceiveBatch {
    /// Native envelope bound to the authenticated login. None is legacy filehelper only.
    pub route: Option<ReceivedRoute>,
    /// Owned inline type34 bytes; never serialized in message listings.
    pub inline_voice: Option<zeroize::Zeroizing<Vec<u8>>>,
    pub context: SendContext,
    pub dropped: u32,
    pub message: Option<ReceivedText>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiveCursor {
    pub proof: String,
    pub last_id: Option<String>,
    /// Keyed identity/epoch token; no account identifier from Weixin on disk.
    pub epoch: String,
    pub sequence: u64,
    pub dropped: u32,
    pub gaps: u64,
}
pub struct ProtectedReceivedText {
    pub account_id: String,
    pub id: String,
    pub content_digest: String,
    pub wrapped_key: Vec<u8>,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}
pub struct ProtectedReceivedVoice {
    pub file: crate::file::ProtectedFile,
    pub observation_id: String,
    pub proof: String,
}
pub struct ReceiveCommit<'a> {
    pub voice: Option<&'a ProtectedReceivedVoice>,
    pub resolve_author: bool,
    pub account_id: &'a str,
    pub connection_revision: i64,
    pub expected: Option<&'a ReceiveCursor>,
    pub next: &'a ReceiveCursor,
    pub message: Option<&'a ProtectedReceivedText>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivedTextPayload {
    pub schema_version: u32,
    pub account_id: String,
    pub id: String,
    /// Authenticated local login identity; not the sender of the observed item.
    pub sender_id: String,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ReceivedRoute>,
    pub observed_at: String,
    pub message: ReceivedText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_author_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_at_user_list: Option<Vec<String>>,
}

/// A group envelope identifies the group, not the individual member author.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivedRoute {
    pub sender: String,
    pub receiver: String,
    pub conversation: String,
}
pub(crate) fn routed_identity(value: &str) -> bool {
    !value.is_empty()
        && value.len() < 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
}
impl ReceivedRoute {
    pub fn valid_for(&self, login: &str) -> bool {
        routed_identity(login)
            && routed_identity(&self.sender)
            && routed_identity(&self.receiver)
            && routed_identity(&self.conversation)
            && if self.sender == login {
                self.conversation == self.receiver
            } else {
                self.receiver == login && self.conversation == self.sender
            }
    }
}
impl Drop for ReceivedRoute {
    fn drop(&mut self) {
        self.sender.zeroize();
        self.receiver.zeroize();
        self.conversation.zeroize();
    }
}
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageAuthorSource {
    #[default]
    Unknown,
    WechatPrivateConversation,
    WechatMessageDatabase,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageAuthor {
    pub id: Option<String>,
    pub source: MessageAuthorSource,
}
impl MessageAuthor {
    pub fn from_database(sender: Option<&str>) -> Self {
        sender
            .filter(|id| author_username(id))
            .map_or_else(Self::default, |id| Self {
                id: Some(id.to_owned()),
                source: MessageAuthorSource::WechatMessageDatabase,
            })
    }
    pub fn from_received(payload: &ReceivedTextPayload) -> Self {
        let Some(route) = payload.route.as_ref().filter(|route| {
            route.valid_for(&payload.sender_id)
                && route.conversation == payload.target_id
                && route.receiver == payload.sender_id
                && route.conversation != payload.sender_id
        }) else {
            return Self::default();
        };
        if crate::live::is_group_account(&route.conversation) {
            Self::from_database(
                payload
                    .group_author_id
                    .as_deref()
                    .filter(|id| *id != payload.sender_id),
            )
        } else if author_username(&route.conversation)
            && !matches!(
                route.conversation.as_str(),
                "weixin" | "fmessage" | "filehelper"
            )
        {
            Self {
                id: Some(route.conversation.clone()),
                source: MessageAuthorSource::WechatPrivateConversation,
            }
        } else {
            Self::default()
        }
    }
}
impl Drop for MessageAuthor {
    fn drop(&mut self) {
        self.id.zeroize();
    }
}
pub fn author_username(id: &str) -> bool {
    routed_identity(id) && !id.contains('@')
}

#[derive(Serialize, Deserialize)]
pub struct MessageMentions {
    pub member_ids: Vec<String>,
    pub all: bool,
    pub source: MentionSource,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MentionSource {
    WechatMessageDatabase,
    Unknown,
}
impl MessageMentions {
    pub fn from_database(users: Option<&[String]>) -> Self {
        let users = users.filter(|ids| {
            ids.len() <= 256
                && ids
                    .iter()
                    .all(|id| id == "notify@all" || author_username(id))
        });
        let Some(users) = users else {
            return Self {
                member_ids: Vec::new(),
                all: false,
                source: MentionSource::Unknown,
            };
        };
        let mut seen = std::collections::HashSet::new();
        Self {
            member_ids: users
                .iter()
                .filter(|id| *id != "notify@all" && seen.insert(id.as_str()))
                .cloned()
                .collect(),
            all: users.iter().any(|id| id == "notify@all"),
            source: MentionSource::WechatMessageDatabase,
        }
    }
}

#[derive(Serialize)]
pub struct ReceivedTextRow {
    /// Product-local page position, not a Weixin server sequence.
    pub position: i64,
    pub message_type: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_subtype: Option<u32>,
    pub author: MessageAuthor,
    pub mentions: MessageMentions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<crate::message_card::FileDisplay>,
    pub payload: ReceivedTextPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<crate::message_card::DisplayContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<crate::message_card::InboundQuote>,
}
#[derive(Serialize)]
pub struct ReceiveProgress {
    pub stored: bool,
    pub acknowledged: bool,
    pub gaps: u64,
}
