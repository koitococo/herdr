use std::io::{self, Write as _};
use std::time::Instant;

use super::endpoint::{ClientEndpointId, EndpointRegistry};
use crate::protocol::clipboard::{
    valid_id, HostReply, HostRequest, CAPABILITY, HOST_KIND, REPLY_KIND, TIMEOUT,
};
use crate::protocol::ClientMessage;

#[derive(Default)]
pub(super) struct Relay {
    next_host_id: u64,
    pending: Option<PendingRead>,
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
}

fn negotiated(endpoints: &EndpointRegistry, endpoint: &ClientEndpointId) -> bool {
    endpoints
        .connection(endpoint)
        .is_some_and(|connection| connection.negotiation.supports_capability(CAPABILITY))
}

impl Relay {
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
        let Some(query) = request.escape() else {
            return;
        };
        self.expire(endpoints, now);
        let status = if !host_available {
            "EPERM"
        } else if self.pending.is_some() {
            "EBUSY"
        } else {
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
