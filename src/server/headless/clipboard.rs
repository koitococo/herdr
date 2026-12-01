use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::layout::PaneId;
use crate::protocol::clipboard::{
    self, HostReply, HostRequest, PaneRequest, PasteNotice, PasteTarget,
};
use crate::protocol::ServerMessage;
use crate::terminal::TerminalId;

use super::HeadlessServer;

#[derive(Default)]
pub(super) struct ClipboardReads {
    hosts: HashSet<u64>,
    pending: HashMap<u64, PendingRead>,
    paste_hosts: HashMap<u64, Option<PasteRoute>>,
    grants: HashMap<u64, PasteGrant>,
    next_id: u64,
}

struct PasteRoute {
    pane_id: PaneId,
    workspace_id: String,
    target: PasteTarget,
}

struct PasteGrant {
    pane_id: PaneId,
    notice: PasteNotice,
    deadline: Instant,
}

impl PasteGrant {
    fn permits(
        &self,
        now: Instant,
        pane_id: PaneId,
        terminal_id: &TerminalId,
        request: &PaneRequest,
    ) -> bool {
        now < self.deadline
            && self.pane_id == pane_id
            && self.notice.target.terminal_id == terminal_id.as_str()
            && self.notice.primary == request.primary
            && request.paste_token.as_deref() == Some(self.notice.token.as_str())
            && clipboard::paste_mimes_allow(&self.notice.mime_list, &request.mime_list)
    }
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
        self.pending
            .values()
            .map(|read| read.deadline)
            .chain(self.grants.values().map(|grant| grant.deadline))
            .min()
    }

    pub(super) fn forget_pane(&mut self, pane_id: PaneId) {
        self.pending.retain(|_, pending| pending.pane_id != pane_id);
        self.grants.retain(|_, grant| grant.pane_id != pane_id);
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
            self.clipboard_reads.paste_hosts.remove(&client_id);
            self.clipboard_reads.grants.remove(&client_id);
            if let Some(pending) = self.clipboard_reads.pending.remove(&client_id) {
                self.finish_clipboard_read(&pending, pending.request.denial());
            }
        }
    }

    pub(super) fn clipboard_paste_host_changed(&mut self, client_id: u64, supported: bool) {
        if supported
            && self
                .clients
                .get(&client_id)
                .is_some_and(|client| client.is_shell_client())
        {
            self.clipboard_reads
                .paste_hosts
                .entry(client_id)
                .or_insert(None);
            if let Some(next) = self.next_clipboard_paste_target(client_id) {
                self.send_clipboard_paste_target(client_id, next);
            }
        } else {
            self.clipboard_reads.paste_hosts.remove(&client_id);
            self.clipboard_reads.grants.remove(&client_id);
        }
    }

    fn eligible_paste_target(&self, client_id: u64) -> Option<(usize, PaneId, &TerminalId)> {
        if !self.clients.get(&client_id)?.is_active_shell_client() {
            return None;
        }
        let target = self.shell_target_for_client(client_id)?;
        let tab = self
            .app
            .state
            .workspaces
            .get(target.workspace_index)?
            .tabs
            .get(target.tab_index)?;
        let pane_id = tab.layout.focused();
        let terminal_id = &tab.panes.get(&pane_id)?.attached_terminal_id;
        self.app
            .terminal_runtimes
            .get(terminal_id)?
            .kitty_paste_enabled()
            .then_some((target.workspace_index, pane_id, terminal_id))
    }

    pub(super) fn stream_clipboard_paste_targets(&mut self) {
        // Resolve only the focused pane of negotiated clients and allocate
        // updates only when their clipboard route actually changes.
        let changed: Vec<_> = self
            .clipboard_reads
            .paste_hosts
            .keys()
            .filter_map(|&id| Some((id, self.next_clipboard_paste_target(id)?)))
            .collect();
        for (id, next) in changed {
            self.send_clipboard_paste_target(id, next);
        }
    }

    fn next_clipboard_paste_target(&self, client_id: u64) -> Option<Option<PasteRoute>> {
        let previous = self.clipboard_reads.paste_hosts.get(&client_id)?;
        let desired = self.eligible_paste_target(client_id);
        let unchanged = match (previous, desired) {
            (None, None) => true,
            (Some(old), Some((workspace_index, pane_id, terminal_id))) => {
                old.pane_id == pane_id
                    && old.workspace_id == self.app.state.workspaces[workspace_index].id
                    && old.target.terminal_id == terminal_id.as_str()
            }
            _ => false,
        };
        if unchanged {
            return None;
        }
        Some(desired.and_then(|(workspace_index, pane_id, terminal_id)| {
            Some(PasteRoute {
                pane_id,
                workspace_id: self.app.state.workspaces[workspace_index].id.clone(),
                target: PasteTarget {
                    pane_id: self.app.public_pane_id(workspace_index, pane_id)?,
                    terminal_id: terminal_id.as_str().into(),
                },
            })
        }))
    }

    fn send_clipboard_paste_target(&mut self, client_id: u64, next: Option<PasteRoute>) {
        let Ok(data) = serde_json::to_string(&next.as_ref().map(|route| &route.target)) else {
            return;
        };
        self.clipboard_reads.paste_hosts.insert(client_id, next);
        self.send_to_client(
            client_id,
            ServerMessage::EndpointControl {
                kind: clipboard::PASTE_TARGET_KIND.into(),
                data,
            },
        );
    }

    pub(super) fn accept_clipboard_paste(&mut self, client_id: u64, notice: PasteNotice) {
        let Some(route) = self
            .clipboard_reads
            .paste_hosts
            .get(&client_id)
            .and_then(Option::as_ref)
        else {
            return;
        };
        let Some((_, pane_id, terminal_id)) = self.eligible_paste_target(client_id) else {
            return;
        };
        if route.target != notice.target
            || route.pane_id != pane_id
            || notice.target.terminal_id != terminal_id.as_str()
        {
            return;
        }
        let Some(packets) = notice.packets() else {
            return;
        };
        let terminal_id = terminal_id.clone();
        if let Some(runtime) = self.app.terminal_runtimes.get(&terminal_id) {
            self.clipboard_reads.grants.insert(
                client_id,
                PasteGrant {
                    pane_id,
                    notice,
                    deadline: Instant::now() + clipboard::PASTE_TTL,
                },
            );
            runtime.write_clipboard_response(packets);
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
        let client_id = if request.paste_token.is_some() {
            let now = Instant::now();
            self.clipboard_reads
                .grants
                .iter()
                .find_map(|(&client_id, grant)| {
                    grant
                        .permits(now, pane_id, &terminal_id, &request)
                        .then_some(client_id)
                })
        } else {
            self.foreground_client_id.filter(|id| {
                self.clipboard_reads.hosts.contains(id)
                    && self.clients.get(id).is_some_and(|client| {
                        client.is_active_shell_client()
                            && client.outer_terminal_focus != Some(false)
                    })
                    && self
                        .shell_focus_target(*id)
                        .is_some_and(|target| target.pane_id == pane_id)
            })
        };
        let Some(client_id) = client_id else {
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
            paste_token: request.paste_token.clone(),
        }) else {
            runtime.write_clipboard_response(request.denial());
            return;
        };
        if request.paste_token.is_some() {
            self.clipboard_reads.grants.remove(&client_id);
        }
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
        self.clipboard_reads
            .grants
            .retain(|_, grant| now < grant.deadline);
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
                paste_token: None,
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

    #[test]
    fn kitty_paste_grant_is_scoped_to_origin_location_mime_and_lifetime() {
        let pane_id = PaneId::alloc();
        let terminal_id = TerminalId::alloc();
        let now = Instant::now();
        let grant = PasteGrant {
            pane_id,
            notice: PasteNotice {
                target: PasteTarget {
                    pane_id: "w1:p1".into(),
                    terminal_id: terminal_id.as_str().into(),
                },
                token: "cGFzdGU=".into(),
                primary: false,
                mime_list: "aW1hZ2UvcG5n".into(),
            },
            deadline: now + clipboard::PASTE_TTL,
        };
        let mut request = PaneRequest {
            id: None,
            primary: false,
            mime_list: "aW1hZ2UvcG5n".into(),
            paste_token: Some("cGFzdGU=".into()),
        };
        assert!(grant.permits(now, pane_id, &terminal_id, &request));
        assert!(!grant.permits(now, PaneId::alloc(), &terminal_id, &request));
        assert!(!grant.permits(now, pane_id, &TerminalId::alloc(), &request));
        assert!(!grant.permits(grant.deadline, pane_id, &terminal_id, &request));
        request.primary = true;
        assert!(!grant.permits(now, pane_id, &terminal_id, &request));
        request.primary = false;
        request.mime_list = "dGV4dC9wbGFpbg==".into();
        assert!(!grant.permits(now, pane_id, &terminal_id, &request));
    }
}
