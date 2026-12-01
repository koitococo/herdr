//! Named endpoint controls for Kitty clipboard reads. The payloads are OSC
//! base64 fields, not terminal escape sequences or general-purpose input.

use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

pub(crate) const CAPABILITY: &str = "clipboard.kitty_read.v1";
pub(crate) const HOST_KIND: &str = "clipboard.kitty_read.host.v1";
pub(crate) const REQUEST_KIND: &str = "clipboard.kitty_read.request.v1";
pub(crate) const REPLY_KIND: &str = "clipboard.kitty_read.reply.v1";
pub(crate) const PASTE_CAPABILITY: &str = "clipboard.kitty_paste.v1";
pub(crate) const PASTE_HOST_KIND: &str = "clipboard.kitty_paste.host.v1";
pub(crate) const PASTE_TARGET_KIND: &str = "clipboard.kitty_paste.target.v1";
pub(crate) const PASTE_NOTICE_KIND: &str = "clipboard.kitty_paste.notice.v1";
pub(crate) const PASTE_TTL: std::time::Duration = std::time::Duration::from_secs(15);
pub(crate) const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
pub(crate) const MAX_MIME_LIST: usize = 4096;
const MAX_DATA: usize = 4096;
pub(crate) const MAX_HOST_PACKET: usize = 8192;

pub(crate) struct PaneRequest {
    pub id: Option<String>,
    pub primary: bool,
    pub mime_list: String,
    pub paste_token: Option<String>,
}

impl std::fmt::Debug for PaneRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaneRequest")
            .field("primary", &self.primary)
            .finish_non_exhaustive()
    }
}

impl PaneRequest {
    pub fn denial(&self) -> Bytes {
        self.status("EPERM")
    }

    pub fn status(&self, status: &str) -> Bytes {
        self.response(status, None, None)
    }

    pub fn response(&self, status: &str, mime: Option<&str>, payload: Option<&str>) -> Bytes {
        use std::fmt::Write;
        let mut out = format!("\x1b]5522;type=read:status={status}");
        if status == "OK" && self.primary {
            out.push_str(":loc=primary");
        }
        if let Some(id) = self.id.as_deref().filter(|id| valid_id(id)) {
            let _ = write!(out, ":id={id}");
        }
        if let Some(mime) = mime {
            let _ = write!(out, ":mime={mime}");
        }
        if let Some(payload) = payload {
            let _ = write!(out, ";{payload}");
        }
        out.push_str("\x1b\\");
        Bytes::from(out)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct HostRequest {
    pub id: String,
    pub primary: bool,
    pub mime_list: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_token: Option<String>,
}

impl HostRequest {
    pub fn escape(&self) -> Option<String> {
        if !valid_id(&self.id) || decode_mime_list(&self.mime_list).is_none() {
            return None;
        }
        let loc = if self.primary { ":loc=primary" } else { "" };
        let mut request = format!("\x1b]5522;type=read{loc}:id={}", self.id);
        if let Some(token) = self.paste_token.as_deref() {
            if !valid_paste_token(token) {
                return None;
            }
            request.push_str(":pw=");
            request.push_str(token);
            request.push_str(":name=UGFzdGUgZXZlbnQ=");
        }
        request.push(';');
        request.push_str(&self.mime_list);
        request.push_str("\x1b\\");
        Some(request)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PasteTarget {
    pub pane_id: String,
    pub terminal_id: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PasteNotice {
    pub target: PasteTarget,
    pub token: String,
    pub primary: bool,
    pub mime_list: String,
}

impl std::fmt::Debug for PasteNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasteNotice")
            .field("primary", &self.primary)
            .finish_non_exhaustive()
    }
}

impl PasteNotice {
    pub fn packets(&self) -> Option<Bytes> {
        if !valid_paste_token(&self.token) || decode_mime_list(&self.mime_list).is_none() {
            return None;
        }
        let loc = if self.primary { ":loc=primary" } else { "" };
        Some(Bytes::from(format!(
            "\x1b]5522;type=read:status=OK{loc}:pw={}\x1b\\\
             \x1b]5522;type=read:status=DATA:mime=Lg==;{}\x1b\\\
             \x1b]5522;type=read:status=DONE\x1b\\",
            self.token, self.mime_list
        )))
    }
}

pub(crate) enum PastePacket {
    Start {
        token: String,
        primary: bool,
    },
    Data {
        token: Option<String>,
        mime_list: String,
    },
    Done {
        token: Option<String>,
    },
}

/// Kitty sends ID-less status records for a host-initiated paste. Never
/// reinterpret a correlated reply, a general OSC, or a write as a paste.
pub(crate) fn parse_paste_packet(body: &str) -> Option<PastePacket> {
    if body.len() > MAX_HOST_PACKET {
        return None;
    }
    let (metadata, payload) = body
        .split_once(';')
        .map_or((body, None), |(m, p)| (m, Some(p)));
    let (mut kind, mut status, mut mime, mut token, mut loc) = (None, None, None, None, None);
    for field in metadata.split(':') {
        let (key, value) = field.split_once('=')?;
        let slot = match key {
            "type" => &mut kind,
            "status" => &mut status,
            "mime" => &mut mime,
            "pw" if valid_paste_token(value) => &mut token,
            "loc" if value == "primary" => &mut loc,
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    if kind != Some("read") {
        return None;
    }
    let primary = loc.is_some();
    let token = token.map(str::to_owned);
    match (status?, mime, payload) {
        ("OK", None, None) => Some(PastePacket::Start {
            token: token?,
            primary,
        }),
        ("DATA", Some("Lg=="), Some(list)) if !primary && decode_mime_list(list).is_some() => {
            Some(PastePacket::Data {
                token,
                mime_list: list.to_owned(),
            })
        }
        ("DONE", None, None) if !primary => Some(PastePacket::Done { token }),
        _ => None,
    }
}

pub(crate) fn valid_paste_token(token: &str) -> bool {
    decode_string(token, 256).is_some_and(|token| !token.is_empty())
}

pub(crate) fn paste_mimes_allow(offered: &str, requested: &str) -> bool {
    let Some(offered) = decode_mime_list(offered) else {
        return false;
    };
    decode_mime_list(requested).is_some_and(|requested| {
        requested.split_ascii_whitespace().all(|mime| {
            mime != "."
                && offered
                    .split_ascii_whitespace()
                    .any(|candidate| candidate == mime)
        })
    })
}

// The payload and MIME labels must be validated before they are written into a PTY.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HostReply {
    pub id: String,
    pub status: String,
    pub mime: Option<String>,
    pub payload: Option<String>,
}

impl HostReply {
    pub fn validate(&self) -> bool {
        if !valid_id(&self.id) {
            return false;
        }
        match self.status.as_str() {
            "DATA" => {
                self.mime.as_deref().and_then(decode_mime).is_some()
                    && self.payload.as_deref().is_none_or(|p| {
                        p.len() <= MAX_DATA.div_ceil(3) * 4
                            && STANDARD.decode(p).is_ok_and(|p| p.len() <= MAX_DATA)
                    })
            }
            "OK" | "DONE" | "EPERM" | "ENOSYS" | "EBUSY" => {
                self.mime.is_none() && self.payload.is_none()
            }
            _ => false,
        }
    }
}

pub(crate) fn parse_host_reply(body: &str) -> Option<HostReply> {
    if body.len() > MAX_HOST_PACKET {
        return None;
    }
    let (metadata, payload) = body
        .split_once(';')
        .map_or((body, None), |(m, p)| (m, Some(p)));
    let (mut kind, mut id, mut status, mut mime) = (None, None, None, None);
    for field in metadata.split(':') {
        let (key, value) = field.split_once('=')?;
        let slot = match key {
            "type" => &mut kind,
            "id" => &mut id,
            "status" => &mut status,
            "mime" => &mut mime,
            // The requested location is retained on the server. Do not relay
            // authorization tokens or unsolicited paste events in this path.
            "loc" if value == "primary" => continue,
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    if kind != Some("read") {
        return None;
    }
    let reply = HostReply {
        id: id?.into(),
        status: status?.into(),
        mime: mime.map(str::to_owned),
        payload: payload.map(str::to_owned),
    };
    reply.validate().then_some(reply)
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_+.".contains(&b))
}

pub(crate) fn decode_mime_list(list: &str) -> Option<String> {
    let decoded = decode_string(list, MAX_MIME_LIST)?;
    let mut names = decoded.split_ascii_whitespace().peekable();
    (names.peek().is_some() && names.all(valid_mime)).then_some(decoded)
}

pub(crate) fn decode_mime(mime: &str) -> Option<String> {
    let mime = decode_string(mime, MAX_MIME_LIST)?;
    valid_mime(&mime).then_some(mime)
}

fn decode_string(value: &str, limit: usize) -> Option<String> {
    if value.len() > limit {
        return None;
    }
    String::from_utf8(STANDARD.decode(value).ok()?).ok()
}

fn valid_mime(mime: &str) -> bool {
    !mime.is_empty() && mime.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kitty_read_reply_requires_correlated_well_formed_payload() {
        let reply = parse_host_reply("type=read:status=DATA:id=herdr-3:mime=dGV4dC9wbGFpbg==;YQ==")
            .unwrap();
        let request = PaneRequest {
            id: Some("caller.1".into()),
            primary: false,
            mime_list: "dGV4dC9wbGFpbg==".into(),
            paste_token: None,
        };
        assert_eq!(
            request.response(
                &reply.status,
                reply.mime.as_deref(),
                reply.payload.as_deref()
            ),
            "\x1b]5522;type=read:status=DATA:id=caller.1:mime=dGV4dC9wbGFpbg==;YQ==\x1b\\"
        );
        for body in [
            "type=read:status=OK",
            "type=read:status=OK:id=herdr-3:pw=cHc=",
            "type=read:status=DATA:id=herdr-3:mime=dGV4dC9wbGFpbg==;Y!==",
            "type=read:status=DONE:id=herdr-3:id=herdr-4",
        ] {
            assert!(parse_host_reply(body).is_none(), "{body}");
        }
    }

    #[test]
    fn kitty_paste_packets_distinguish_announcements_from_read_replies() {
        assert!(matches!(
            parse_paste_packet("type=read:status=OK:loc=primary:pw=dG9rZW4="),
            Some(PastePacket::Start { primary: true, token }) if token == "dG9rZW4="
        ));
        assert!(matches!(
            parse_paste_packet("type=read:status=DATA:mime=Lg==;aW1hZ2UvcG5n"),
            Some(PastePacket::Data { token: None, .. })
        ));
        assert!(parse_paste_packet("type=read:status=DONE:id=a:pw=dG9rZW4=").is_none());
        assert!(parse_paste_packet("type=read:status=OK:pw=").is_none());
        assert!(parse_paste_packet("type=read:status=DATA:mime=aW1hZ2UvcG5n;YQ==").is_none());
        assert!(paste_mimes_allow("aW1hZ2UvcG5n", "aW1hZ2UvcG5n"));
        assert!(!paste_mimes_allow("aW1hZ2UvcG5n", "dGV4dC9wbGFpbg=="));
    }
}
