//! Read projection only. The reference comes from the native type-57 envelope;
//! it is not a claim that the original row or its media are still available.
use super::{DisplayContent, Node, app_node, display, document, parse_app, records};
use crate::{
    live::is_group_account,
    receive::{ReceivedRoute, ReceivedTextPayload, routed_identity},
};
use serde::Serialize;
use zeroize::Zeroize;

#[derive(Serialize)]
pub struct InboundQuote {
    pub reply_text: String,
    pub target: QuoteTarget,
}
#[derive(Default, Serialize)]
pub struct QuoteTarget {
    pub conversation: Option<String>,
    pub server_id: Option<String>,
    pub message_type: Option<u64>,
    pub text: Option<String>,
    pub preview: Option<String>,
    pub author_id: Option<String>,
}
impl Drop for InboundQuote {
    fn drop(&mut self) {
        self.reply_text.zeroize();
    }
}
impl Drop for QuoteTarget {
    fn drop(&mut self) {
        self.conversation.zeroize();
        self.server_id.zeroize();
        self.text.zeroize();
        self.preview.zeroize();
        self.author_id.zeroize();
    }
}

pub fn display_received(
    payload: &ReceivedTextPayload,
) -> (Option<DisplayContent>, Option<InboundQuote>, Option<u32>) {
    let kind = payload.message.message_type;
    let Some(body) = payload.message.metadata.as_deref() else {
        return (None, None, None);
    };
    if kind != 49 {
        return (display(kind, body), None, None);
    }
    let route = payload.route.as_ref().filter(|route| {
        route.valid_for(&payload.sender_id) && route.conversation == payload.target_id
    });
    let xml = received_xml(payload).unwrap_or(body);
    let Ok(root) = document(xml) else {
        return (None, None, None);
    };
    let Ok((app, subtype)) = app_node(&root) else {
        return (None, None, None);
    };
    let quote = (subtype == 57).then(|| project(app, route)).flatten();
    let card = match parse_app(app, subtype) {
        Ok(Some(card)) => Some(DisplayContent::Card(card)),
        Ok(None) => {
            records::extract(kind, xml)
                .ok()
                .flatten()
                .map(|detail| DisplayContent::Record {
                    kind: "record",
                    detail,
                })
        }
        Err(_) => None,
    };
    (card, quote, Some(subtype))
}

fn nonempty(value: &str) -> Option<&str> {
    (!value.trim().is_empty()).then_some(value)
}
fn server_id(value: &str) -> Option<String> {
    let valid = value
        .parse::<u64>()
        .is_ok_and(|id| id != 0 && id.to_string() == value)
        || value
            .parse::<i64>()
            .is_ok_and(|id| id < 0 && id.to_string() == value);
    valid.then(|| value.into())
}
fn binding<'a>(refer: &'a Node, route: &'a ReceivedRoute) -> (Option<&'a str>, Option<&'a str>) {
    let Ok(from) = refer.value("fromusr") else {
        return (None, None);
    };
    let chat = refer.value("chatusr").ok();
    let conversation = route.conversation.as_str();
    if is_group_account(conversation) {
        if from != conversation {
            return (None, None);
        }
        return (
            Some(conversation),
            chat.filter(|id| routed_identity(id) && !id.contains('@')),
        );
    }
    // The login can appear in many private conversations. Alone, it is not
    // evidence that the referenced message belongs to this particular peer.
    if from != conversation {
        return (None, None);
    }
    // An explicit conflicting sender field must not turn a display name or a
    // transport endpoint into a confirmed author.
    (
        Some(conversation),
        chat.filter(|id| id.is_empty() || *id == from).map(|_| from),
    )
}

fn project(app: &Node, route: Option<&ReceivedRoute>) -> Option<InboundQuote> {
    let reply_text = app.child("title").ok()??;
    if !reply_text.children.is_empty() {
        return None;
    }
    let mut target = QuoteTarget::default();
    if let Ok(Some(refer)) = app.child("refermsg") {
        target.server_id = refer.value("svrid").ok().and_then(server_id);
        // Native application types can be encoded above 32 bits. Return only a
        // safely representable type number; the *ID* always stays a string.
        target.message_type = refer
            .value("type")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|kind| (1..=9_007_199_254_740_991).contains(kind));
        if let Some(route) = route {
            let (conversation, author) = binding(refer, route);
            target.conversation = conversation.map(str::to_owned);
            if target.server_id.is_some() {
                target.author_id = author.map(str::to_owned);
            }
        }
        if let Some(content) = refer.value("content").ok().and_then(nonempty) {
            if target.message_type == Some(1) {
                target.text = Some(content.into());
            } else if target
                .message_type
                .is_some_and(|kind| kind & 0xffff_ffff == 49)
            {
                target.preview = card_title(content);
            }
        }
    }
    Some(InboundQuote {
        reply_text: reply_text.text.to_string(),
        target,
    })
}

fn card_title(xml: &str) -> Option<String> {
    let root = document(xml).ok()?;
    let (app, kind) = app_node(&root).ok()?;
    if !matches!(kind, 3 | 4 | 5 | 6 | 19 | 33 | 36) {
        return None;
    }
    nonempty(app.value("title").ok()?).map(str::to_owned)
}

/// Only an authenticated group route allows removal of a transport prefix.
pub fn received_xml(payload: &ReceivedTextPayload) -> Option<&str> {
    let body = payload.message.metadata.as_deref()?;
    let route = payload.route.as_ref().filter(|route| {
        route.valid_for(&payload.sender_id) && route.conversation == payload.target_id
    });
    // Strip only the known group framing, and never use its member as the
    // referenced author: it belongs to the *current* reply.
    let mut xml = body.trim_start();
    if route.is_some_and(|r| is_group_account(&r.conversation)) && !xml.starts_with('<') {
        if let Some((prefix, rest)) = xml.split_once(
            ":
",
        ) && routed_identity(prefix)
            && rest.starts_with('<')
        {
            xml = rest;
        }
    }
    Some(xml)
}
