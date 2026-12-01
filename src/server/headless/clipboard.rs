use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::layout::PaneId;
use crate::protocol::clipboard::{self, HostReply, HostRequest, PaneRequest};
use crate::protocol::ServerMessage;
use crate::terminal::TerminalId;

use super::HeadlessServer;

#[derive(Default)]
pub(super) struct ClipboardReads {
    hosts: HashSet<u64>,
    pending: HashMap<u64, PendingRead>,
    next_id: u64,
}

struct PendingRead {
    id: String,
    pane_id: PaneId,
    terminal_id: TerminalId,
    request: PaneRequest,
    requested_mimes: String,
    deadline: Instant,
    opened: bool,
}

impl PendingRead {
    fn accepts(&self, reply: &HostReply) -> bool {
        self.id == reply.id
            && reply.validate()
            && match reply.status.as_str() {
                "DATA" => {
                    self.opened
                        && reply
                            .mime
                            .as_deref()
                            .and_then(clipboard::decode_mime)
                            .is_some_and(|mime| {
                                self.requested_mimes
                                    .split_ascii_whitespace()
                                    .any(|requested| requested == mime)
                            })
                }
                "OK" => !self.opened,
                "DONE" => self.opened,
                _ => true,
            }
    }
}

impl ClipboardReads {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending.values().map(|read| read.deadline).min()
    }

    pub(super) fn forget_pane(&mut self, pane_id: PaneId) {
        self.pending.retain(|_, pending| pending.pane_id != pane_id);
    }
}

impl HeadlessServer {
    pub(super) fn clipboard_host_changed(&mut self, client_id: u64, supported: bool) {
        if supported
            && self
                .clients
                .get(&client_id)
                .is_some_and(|client| client.is_shell_client())
        {
            self.clipboard_reads.hosts.insert(client_id);
        } else {
            self.clipboard_reads.hosts.remove(&client_id);
            if let Some(pending) = self.clipboard_reads.pending.remove(&client_id) {
                self.finish_clipboard_read(&pending, pending.request.denial());
            }
        }
    }

    pub(super) fn start_clipboard_read(&mut self, pane_id: PaneId, request: PaneRequest) {
        let Some((_, pane)) = self.app.find_pane(pane_id) else {
            return;
        };
        let terminal_id = pane.attached_terminal_id.clone();
        let Some(runtime) = self.app.terminal_runtimes.get(&terminal_id) else {
            return;
        };
        let Some(client_id) = self.foreground_client_id.filter(|id| {
            self.clipboard_reads.hosts.contains(id)
                && self.clients.get(id).is_some_and(|client| {
                    client.is_active_shell_client() && client.outer_terminal_focus != Some(false)
                })
                && self
                    .shell_focus_target(*id)
                    .is_some_and(|target| target.pane_id == pane_id)
        }) else {
            runtime.write_clipboard_response(request.denial());
            return;
        };
        if self.clipboard_reads.pending.contains_key(&client_id)
            || self
                .clipboard_reads
                .pending
                .values()
                .any(|pending| pending.pane_id == pane_id)
        {
            runtime.write_clipboard_response(request.status("EBUSY"));
            return;
        }
        let Some(requested_mimes) = clipboard::decode_mime_list(&request.mime_list) else {
            runtime.write_clipboard_response(request.denial());
            return;
        };
        self.clipboard_reads.next_id += 1;
        let id = format!("herdr-{}", self.clipboard_reads.next_id);
        let Ok(data) = serde_json::to_string(&HostRequest {
            id: id.clone(),
            primary: request.primary,
            mime_list: request.mime_list.clone(),
        }) else {
            runtime.write_clipboard_response(request.denial());
            return;
        };
        // Store before sending, so a failed writer's teardown can deny this read.
        self.clipboard_reads.pending.insert(
            client_id,
            PendingRead {
                id,
                pane_id,
                terminal_id,
                request,
                requested_mimes,
                deadline: Instant::now() + clipboard::TIMEOUT,
                opened: false,
            },
        );
        if !self.send_to_client(
            client_id,
            ServerMessage::EndpointControl {
                kind: clipboard::REQUEST_KIND.into(),
                data,
            },
        ) {
            self.clipboard_host_changed(client_id, false);
        }
    }

    pub(super) fn handle_clipboard_reply(&mut self, client_id: u64, reply: HostReply) {
        let Some(pending) = self.clipboard_reads.pending.get_mut(&client_id) else {
            return;
        };
        if !pending.accepts(&reply) {
            return;
        }
        pending.opened = true;
        let bytes = pending.request.response(
            &reply.status,
            reply.mime.as_deref(),
            reply.payload.as_deref(),
        );
        if matches!(reply.status.as_str(), "OK" | "DATA") {
            let pending = &self.clipboard_reads.pending[&client_id];
            self.finish_clipboard_read(pending, bytes);
        } else if let Some(pending) = self.clipboard_reads.pending.remove(&client_id) {
            self.finish_clipboard_read(&pending, bytes);
        }
    }

    pub(super) fn expire_clipboard_reads(&mut self, now: Instant) {
        // Usually empty; clipboard data is neither accumulated nor broadcast.
        while let Some(client_id) = self
            .clipboard_reads
            .pending
            .iter()
            .find_map(|(&id, read)| (now >= read.deadline).then_some(id))
        {
            if let Some(pending) = self.clipboard_reads.pending.remove(&client_id) {
                self.finish_clipboard_read(&pending, pending.request.denial());
            }
        }
    }

    fn finish_clipboard_read(&self, pending: &PendingRead, bytes: bytes::Bytes) {
        if self
            .app
            .find_pane(pending.pane_id)
            .is_some_and(|(_, pane)| pane.attached_terminal_id == pending.terminal_id)
        {
            if let Some(runtime) = self.app.terminal_runtimes.get(&pending.terminal_id) {
                runtime.write_clipboard_response(bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kitty_read_rejects_data_before_open_and_from_the_wrong_request() {
        let mut read = PendingRead {
            id: "right".into(),
            pane_id: PaneId::alloc(),
            terminal_id: TerminalId::alloc(),
            request: PaneRequest {
                id: None,
                primary: false,
                mime_list: String::new(),
            },
            requested_mimes: "text/plain".into(),
            deadline: Instant::now(),
            opened: false,
        };
        let mut reply = clipboard::parse_host_reply(
            "type=read:status=DATA:id=right:mime=dGV4dC9wbGFpbg==;YQ==",
        )
        .unwrap();
        assert!(!read.accepts(&reply));
        read.opened = true;
        assert!(read.accepts(&reply));
        reply.id = "late".into();
        assert!(!read.accepts(&reply));
        reply.id = "right".into();
        reply.mime = Some("aW1hZ2UvcG5n".into());
        assert!(!read.accepts(&reply));
    }
}
