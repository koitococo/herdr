use std::collections::HashMap;
use std::io::{self, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::endpoint::{ClientEndpointId, EndpointRegistry};
use crate::protocol::clipboard::{
    paste_mimes_allow, valid_id, HostReply, HostRequest, PasteNotice, PastePacket, PasteTarget,
    CAPABILITY, HOST_KIND, PASTE_CAPABILITY, PASTE_HOST_KIND, PASTE_NOTICE_KIND, PASTE_TTL,
    REPLY_KIND, TIMEOUT,
};
use crate::protocol::ClientMessage;

#[derive(Default)]
pub(super) struct Relay {
    next_host_id: u64,
    pending: Option<PendingRead>,
    paste: PasteRelay,
}

struct PendingRead {
    endpoint: ClientEndpointId,
    generation: u64,
    server_id: String,
    host_id: String,
    deadline: Instant,
}

pub(super) fn advertise(
    endpoints: &mut EndpointRegistry,
    endpoint: &ClientEndpointId,
    supported: bool,
) {
    if negotiated(endpoints, endpoint) {
        endpoints.send_to(
            endpoint,
            &ClientMessage::EndpointControl {
                kind: HOST_KIND.into(),
                data: supported.to_string(),
            },
        );
    }
    if supports_paste(endpoints, endpoint) {
        endpoints.send_to(
            endpoint,
            &ClientMessage::EndpointControl {
                kind: PASTE_HOST_KIND.into(),
                data: supported.to_string(),
            },
        );
    }
}

fn negotiated(endpoints: &EndpointRegistry, endpoint: &ClientEndpointId) -> bool {
    endpoints
        .connection(endpoint)
        .is_some_and(|connection| connection.negotiation.supports_capability(CAPABILITY))
}

fn supports_paste(endpoints: &EndpointRegistry, endpoint: &ClientEndpointId) -> bool {
    endpoints
        .connection(endpoint)
        .is_some_and(|connection| connection.negotiation.supports_capability(PASTE_CAPABILITY))
}

#[derive(Clone, PartialEq, Eq)]
struct PasteRoute {
    endpoint: ClientEndpointId,
    generation: u64,
    target: PasteTarget,
}

struct PasteSequence {
    route: PasteRoute,
    token: String,
    primary: bool,
    mime_list: Option<String>,
    deadline: Instant,
}

impl PasteSequence {
    fn matches(&self, route: &PasteRoute, token: Option<&str>, now: Instant) -> bool {
        self.deadline > now && self.route == *route && token.is_none_or(|token| self.token == token)
    }
}

#[derive(Default)]
struct PasteRelay {
    host_supported: bool,
    suspended: bool,
    epoch: Arc<AtomicU64>,
    next_epoch: u64,
    projected: HashMap<ClientEndpointId, (u64, PasteTarget)>,
    active: Option<PasteRoute>,
    sequence: Option<PasteSequence>,
    grant: Option<(PasteRoute, PasteNotice, Instant)>,
}

fn set_host_paste_mode(enabled: bool) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(if enabled {
        b"\x1b[?5522h"
    } else {
        b"\x1b[?5522l"
    })?;
    stdout.flush()
}

impl Drop for PasteRelay {
    fn drop(&mut self) {
        if self.host_supported {
            let _ = set_host_paste_mode(false);
        }
    }
}

impl PasteRelay {
    fn set_active(&mut self, next: Option<PasteRoute>) -> io::Result<()> {
        if self.active == next {
            return Ok(());
        }
        self.sequence = None;
        self.grant = None;
        self.epoch.store(0, Ordering::Release);
        if self.active.take().is_some() {
            set_host_paste_mode(false)?;
        }
        if next.is_some() {
            set_host_paste_mode(true)?;
            self.next_epoch += 1;
            self.epoch.store(self.next_epoch, Ordering::Release);
        }
        self.active = next;
        Ok(())
    }

    fn assemble(&mut self, packet: PastePacket, now: Instant) -> Option<(PasteRoute, PasteNotice)> {
        let route = self.active.as_ref()?;
        match packet {
            PastePacket::Start { token, primary } => {
                self.sequence = Some(PasteSequence {
                    route: route.clone(),
                    token,
                    primary,
                    mime_list: None,
                    deadline: now + PASTE_TTL,
                });
            }
            PastePacket::Data { token, mime_list } => {
                let mut sequence = self.sequence.take()?;
                if sequence.mime_list.is_none() && sequence.matches(route, token.as_deref(), now) {
                    sequence.mime_list = Some(mime_list);
                    self.sequence = Some(sequence);
                }
            }
            PastePacket::Done { token } => {
                let sequence = self.sequence.take()?;
                if sequence.matches(route, token.as_deref(), now) {
                    return Some((
                        sequence.route,
                        PasteNotice {
                            target: route.target.clone(),
                            token: sequence.token,
                            primary: sequence.primary,
                            mime_list: sequence.mime_list?,
                        },
                    ));
                }
            }
        }
        None
    }

    fn consume(
        &mut self,
        endpoint: &ClientEndpointId,
        generation: u64,
        request: &HostRequest,
        now: Instant,
    ) -> bool {
        let Some((route, notice, deadline)) = self.grant.as_ref() else {
            return false;
        };
        if *deadline <= now
            || self.active.as_ref() != Some(route)
            || route.endpoint != *endpoint
            || route.generation != generation
            || request.paste_token.as_deref() != Some(notice.token.as_str())
            || request.primary != notice.primary
            || !paste_mimes_allow(&notice.mime_list, &request.mime_list)
        {
            return false;
        }
        self.grant = None;
        true
    }
}

impl Relay {
    pub(super) fn new(host_supported: bool) -> io::Result<Self> {
        // Handle a host that already had 5522 set when we attached.
        if host_supported {
            set_host_paste_mode(false)?;
        }
        let mut relay = Self::default();
        relay.paste.host_supported = host_supported;
        Ok(relay)
    }

    pub(super) fn paste_epoch(&self) -> Arc<AtomicU64> {
        self.paste.epoch.clone()
    }

    pub(super) fn power_event(&mut self, event: crate::platform::HostPowerEvent) -> io::Result<()> {
        self.paste.suspended = event == crate::platform::HostPowerEvent::Suspend;
        self.paste.set_active(None)
    }

    pub(super) fn project(
        &mut self,
        endpoints: &EndpointRegistry,
        endpoint: &ClientEndpointId,
        generation: u64,
        data: &str,
    ) {
        if !self.paste.host_supported
            || !endpoints.accepts(endpoint, generation)
            || !supports_paste(endpoints, endpoint)
        {
            return;
        }
        match serde_json::from_str::<Option<PasteTarget>>(data) {
            Ok(Some(target)) => {
                self.paste
                    .projected
                    .insert(endpoint.clone(), (generation, target));
            }
            Ok(None) => {
                self.paste.projected.remove(endpoint);
            }
            Err(_) => {}
        }
    }

    pub(super) fn reconcile_paste(
        &mut self,
        endpoints: &EndpointRegistry,
        input_pane: Option<&str>,
        now: Instant,
    ) -> io::Result<()> {
        let paste = &mut self.paste;
        paste
            .projected
            .retain(|endpoint, (generation, _)| endpoints.accepts(endpoint, *generation));
        let endpoint = endpoints.active_id();
        let eligible = paste.projected.get(endpoint).filter(|(_, target)| {
            !paste.suspended
                && endpoints.active_surface_available()
                && input_pane == Some(target.pane_id.as_str())
        });
        let unchanged = match (&paste.active, eligible) {
            (None, None) => true,
            (Some(active), Some((generation, target))) => {
                &active.endpoint == endpoint
                    && active.generation == *generation
                    && &active.target == target
            }
            _ => false,
        };
        if !unchanged {
            paste.set_active(eligible.map(|(generation, target)| PasteRoute {
                endpoint: endpoint.clone(),
                generation: *generation,
                target: target.clone(),
            }))?;
        }
        if paste
            .sequence
            .as_ref()
            .is_some_and(|sequence| sequence.deadline <= now)
        {
            paste.sequence = None;
        }
        if paste
            .grant
            .as_ref()
            .is_some_and(|(_, _, deadline)| *deadline <= now)
        {
            paste.grant = None;
        }
        Ok(())
    }

    pub(super) fn paste_packet(
        &mut self,
        endpoints: &mut EndpointRegistry,
        epoch: u64,
        packet: PastePacket,
        now: Instant,
    ) {
        if epoch == 0 || self.paste.epoch.load(Ordering::Acquire) != epoch {
            return;
        }
        let Some((route, notice)) = self.paste.assemble(packet, now) else {
            return;
        };
        if let Ok(data) = serde_json::to_string(&notice) {
            let outcome = endpoints.send_to(
                &route.endpoint,
                &ClientMessage::EndpointControl {
                    kind: PASTE_NOTICE_KIND.into(),
                    data,
                },
            );
            if matches!(outcome, super::endpoint::EndpointSendOutcome::Sent) {
                self.paste.grant = Some((route, notice, now + PASTE_TTL));
            }
        }
    }

    pub(super) fn request(
        &mut self,
        endpoints: &mut EndpointRegistry,
        endpoint: &ClientEndpointId,
        generation: u64,
        data: &str,
        now: Instant,
        host_available: bool,
    ) {
        if !negotiated(endpoints, endpoint) {
            return;
        }
        let Ok(mut request) = serde_json::from_str::<HostRequest>(data) else {
            return;
        };
        if !valid_id(&request.id) {
            return;
        }
        // IDs from distinct servers can overlap. Only a client-issued ID is
        // ever sent to the host so a late reply cannot match a later owner.
        self.next_host_id += 1;
        let host_id = format!("h{:x}-{:x}", std::process::id(), self.next_host_id);
        let server_id = std::mem::replace(&mut request.id, host_id);
        let has_paste_token = request.paste_token.is_some();
        self.expire(endpoints, now);
        let status = if !host_available
            || (has_paste_token
                && (!supports_paste(endpoints, endpoint)
                    || !self.paste.consume(endpoint, generation, &request, now)))
        {
            "EPERM"
        } else if self.pending.is_some() {
            "EBUSY"
        } else {
            let Some(query) = request.escape() else {
                return;
            };
            let mut stdout = io::stdout().lock();
            if stdout
                .write_all(query.as_bytes())
                .and_then(|()| stdout.flush())
                .is_ok()
            {
                self.pending = Some(PendingRead {
                    endpoint: endpoint.clone(),
                    generation,
                    server_id,
                    host_id: request.id,
                    deadline: now + TIMEOUT,
                });
                return;
            }
            "ENOSYS"
        };
        send_reply(
            endpoints,
            endpoint,
            &HostReply {
                id: server_id,
                status: status.into(),
                mime: None,
                payload: None,
            },
        );
    }

    pub(super) fn reply(
        &mut self,
        endpoints: &mut EndpointRegistry,
        mut reply: HostReply,
        now: Instant,
    ) {
        self.expire(endpoints, now);
        let Some(pending) = self
            .pending
            .as_ref()
            .filter(|pending| pending.host_id == reply.id)
        else {
            return;
        };
        if matches!(reply.status.as_str(), "OK" | "DATA") {
            reply.id.clone_from(&pending.server_id);
            send_reply(endpoints, &pending.endpoint, &reply);
        } else if let Some(pending) = self.pending.take() {
            reply.id = pending.server_id;
            send_reply(endpoints, &pending.endpoint, &reply);
        }
    }

    fn expire(&mut self, endpoints: &EndpointRegistry, now: Instant) {
        if self.pending.as_ref().is_some_and(|pending| {
            pending.deadline <= now || !endpoints.accepts(&pending.endpoint, pending.generation)
        }) {
            self.pending = None;
        }
    }
}

fn send_reply(endpoints: &mut EndpointRegistry, endpoint: &ClientEndpointId, reply: &HostReply) {
    if let Ok(data) = serde_json::to_string(reply) {
        endpoints.send_to(
            endpoint,
            &ClientMessage::EndpointControl {
                kind: REPLY_KIND.into(),
                data,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::endpoint::{EndpointNegotiation, EndpointTransport, ProfileId};
    use std::sync::mpsc::{self, Sender};

    struct ReplySink(Sender<HostReply>);

    impl EndpointTransport for ReplySink {
        fn send(&mut self, message: &ClientMessage) -> io::Result<()> {
            if matches!(message, ClientMessage::Detach) {
                return Ok(());
            }
            let ClientMessage::EndpointControl { kind, data } = message else {
                panic!("expected clipboard reply control");
            };
            assert_eq!(kind, REPLY_KIND);
            self.0.send(serde_json::from_str(data).unwrap()).unwrap();
            Ok(())
        }
    }

    #[test]
    fn paste_sequences_and_grants_are_bound_to_one_live_route() {
        let now = Instant::now();
        let route = PasteRoute {
            endpoint: ClientEndpointId::Local,
            generation: 2,
            target: PasteTarget {
                pane_id: "pane".into(),
                terminal_id: "terminal".into(),
            },
        };
        let token = "dG9rZW4=";
        let mime_list = "aW1hZ2UvcG5nCg==";
        let start = || PastePacket::Start {
            token: token.into(),
            primary: false,
        };
        let data = |token: Option<&str>| PastePacket::Data {
            token: token.map(str::to_owned),
            mime_list: mime_list.into(),
        };
        let done = || PastePacket::Done {
            token: Some(token.into()),
        };
        let mut relay = PasteRelay::default();
        relay.active = Some(route.clone());

        assert!(relay.assemble(start(), now).is_none());
        assert!(relay.assemble(data(Some("b3RoZXI=")), now).is_none());
        assert!(relay.assemble(done(), now).is_none());

        assert!(relay.assemble(start(), now).is_none());
        assert!(relay.assemble(data(None), now).is_none());
        relay.active.as_mut().unwrap().target.terminal_id = "replacement".into();
        assert!(relay.assemble(done(), now).is_none());
        relay.active = Some(route.clone());

        assert!(relay.assemble(start(), now).is_none());
        assert!(relay.assemble(data(None), now).is_none());
        assert!(relay.assemble(done(), now + PASTE_TTL).is_none());

        assert!(relay.assemble(start(), now).is_none());
        assert!(relay.assemble(data(None), now).is_none());
        let (pinned, notice) = relay.assemble(done(), now).expect("complete paste");
        assert!(pinned == route);
        assert!(relay.assemble(done(), now).is_none());
        relay.grant = Some((pinned, notice, now + PASTE_TTL));

        let mut request = HostRequest {
            id: "read".into(),
            paste_token: Some(token.into()),
            primary: false,
            mime_list: "dGV4dC9wbGFpbg==".into(),
        };
        assert!(!relay.consume(&route.endpoint, route.generation, &request, now));
        request.mime_list = "aW1hZ2UvcG5n".into();
        assert!(!relay.consume(&route.endpoint, route.generation + 1, &request, now));
        request.primary = true;
        assert!(!relay.consume(&route.endpoint, route.generation, &request, now));
        request.primary = false;
        assert!(relay.consume(&route.endpoint, route.generation, &request, now));
        assert!(!relay.consume(&route.endpoint, route.generation, &request, now));
    }

    #[test]
    fn host_reply_follows_request_origin_but_not_a_replacement_connection() {
        let (origin_tx, origin_rx) = mpsc::channel();
        let (remote_tx, remote_rx) = mpsc::channel();
        let origin = ClientEndpointId::Local;
        let remote = ClientEndpointId::Ssh(ProfileId::generate());
        let mut endpoints =
            EndpointRegistry::new(ReplySink(origin_tx), 1, EndpointNegotiation::default());
        endpoints.insert(
            remote.clone(),
            ReplySink(remote_tx),
            1,
            EndpointNegotiation::default(),
            true,
        );
        let now = Instant::now();
        let read = |host_id: &str| PendingRead {
            endpoint: origin.clone(),
            generation: 1,
            server_id: "app-request".into(),
            host_id: host_id.into(),
            deadline: now + TIMEOUT,
        };
        let host_reply = |id: &str, status: &str| HostReply {
            id: id.into(),
            status: status.into(),
            mime: None,
            payload: None,
        };
        let mut relay = Relay {
            next_host_id: 2,
            pending: Some(read("h1")),
            ..Relay::default()
        };

        assert!(endpoints.set_active(&remote));
        relay.reply(&mut endpoints, host_reply("wrong", "DONE"), now);
        assert!(origin_rx.try_recv().is_err());
        relay.reply(&mut endpoints, host_reply("h1", "OK"), now);
        relay.reply(&mut endpoints, host_reply("h1", "DONE"), now);
        for status in ["OK", "DONE"] {
            let reply = origin_rx.try_recv().unwrap();
            assert_eq!(reply.id, "app-request");
            assert_eq!(reply.status, status);
        }
        assert!(remote_rx.try_recv().is_err());
        assert!(relay.pending.is_none());

        relay.pending = Some(read("h2"));
        let (replacement_tx, replacement_rx) = mpsc::channel();
        endpoints.insert(
            origin.clone(),
            ReplySink(replacement_tx),
            2,
            EndpointNegotiation::default(),
            false,
        );
        relay.reply(&mut endpoints, host_reply("h2", "DONE"), now);
        assert!(replacement_rx.try_recv().is_err());
        assert!(relay.pending.is_none());
    }
}
