use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;

use super::endpoint::{ClientEndpointId, EndpointRegistry, EndpointSendOutcome};
use crate::terminal_transfer::{
    encode_cancel, parse_action_and_id, session_error, terminal_response, TransferControl,
    TransferOperation, MAX_TRANSFER_SESSIONS, TRANSFER_DRAIN_TIMEOUT, TRANSFER_IDLE_TIMEOUT,
};

const MAX_PENDING_REPLIES: usize = 2048;
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// Host replies (upload data) that may await server acknowledgement at once.
/// Kept well below the server's PTY input queue so acknowledged data always fits.
const MAX_IN_FLIGHT_REPLIES: usize = 128;
const MAX_IN_FLIGHT_BYTES: usize = 2 * 1024 * 1024;
/// Bounds how long ordinary input can sit behind a stalled transfer.
const WINDOW_WAIT_LIMIT: Duration = Duration::from_secs(35);

#[derive(Debug, Default)]
struct InFlight {
    replies: usize,
    bytes: usize,
}

/// Flow control for host transfer replies.
///
/// Kitty sends upload data without waiting for the program, so the stdin reader
/// acquires space before forwarding each reply and the event loop releases it
/// once the server acknowledges (or the reply is dropped). While the window is
/// full the reader stops reading stdin, and the host terminal is throttled by
/// tty flow control instead of overflowing the endpoint queue.
#[derive(Clone, Debug, Default)]
pub(super) struct TransferWindow(Arc<(Mutex<InFlight>, Condvar)>);

impl TransferWindow {
    pub(super) fn acquire(&self, len: usize) {
        self.acquire_within(len, WINDOW_WAIT_LIMIT);
    }

    /// Returns false when the wait limit elapsed; the reply is admitted anyway so
    /// the reader never stalls indefinitely, and congestion then aborts the transfer.
    fn acquire_within(&self, len: usize, limit: Duration) -> bool {
        let (lock, ready) = &*self.0;
        let deadline = Instant::now() + limit;
        let mut in_flight = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut admitted = true;
        // An empty window always admits one reply, however large.
        while in_flight.replies > 0
            && (in_flight.replies >= MAX_IN_FLIGHT_REPLIES
                || in_flight.bytes.saturating_add(len) > MAX_IN_FLIGHT_BYTES)
        {
            let now = Instant::now();
            if now >= deadline {
                admitted = false;
                break;
            }
            in_flight = ready
                .wait_timeout(in_flight, deadline - now)
                .map(|(guard, _)| guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner().0);
        }
        in_flight.replies += 1;
        in_flight.bytes = in_flight.bytes.saturating_add(len);
        admitted
    }

    fn release(&self, len: usize) {
        let (lock, ready) = &*self.0;
        let mut in_flight = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        in_flight.replies = in_flight.replies.saturating_sub(1);
        in_flight.bytes = in_flight.bytes.saturating_sub(len);
        ready.notify_all();
    }

    #[cfg(test)]
    fn in_flight(&self) -> (usize, usize) {
        let in_flight = self.0 .0.lock().unwrap();
        (in_flight.replies, in_flight.bytes)
    }
}

#[derive(Clone, Debug)]
struct Owner {
    endpoint_id: ClientEndpointId,
    generation: u64,
    boot_id: String,
    terminal_id: String,
}

impl Owner {
    fn matches(
        &self,
        endpoint: &ClientEndpointId,
        generation: u64,
        control: &TransferControl,
    ) -> bool {
        self.endpoint_id == *endpoint
            && self.generation == generation
            && self.boot_id == control.boot_id
            && self.terminal_id == control.terminal_id
    }
}

#[derive(Debug)]
struct TransferRoute {
    owner: Owner,
    touched: Instant,
    finishing: bool,
    retired: bool,
}

#[derive(Debug)]
struct PendingReply {
    owner: Owner,
    session_id: String,
    sent: Instant,
    response: Vec<u8>,
    /// Window space acquired by the stdin reader for this reply.
    window_bytes: usize,
}

#[derive(Debug, Default)]
pub(super) struct ClientTransferState {
    routes: HashMap<String, TransferRoute>,
    pending: HashMap<String, PendingReply>,
    next_request_id: u64,
    cleanup_on_drop: bool,
    window: TransferWindow,
}

impl ClientTransferState {
    pub(super) fn new() -> Self {
        Self {
            routes: HashMap::new(),
            pending: HashMap::new(),
            next_request_id: 0,
            cleanup_on_drop: true,
            window: TransferWindow::default(),
        }
    }

    pub(super) fn window(&self) -> TransferWindow {
        self.window.clone()
    }

    fn remove_pending(&mut self, request_id: &str) {
        if let Some(pending) = self.pending.remove(request_id) {
            self.window.release(pending.window_bytes);
        }
    }

    fn retain_pending(&mut self, mut keep: impl FnMut(&PendingReply) -> bool) {
        let window = &self.window;
        self.pending.retain(|_, pending| {
            let kept = keep(pending);
            if !kept {
                window.release(pending.window_bytes);
            }
            kept
        });
    }

    fn request(
        &mut self,
        owner: &Owner,
        operation: TransferOperation,
    ) -> (String, crate::protocol::ClientMessage) {
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let id = format!("terminal-transfer-{}", self.next_request_id);
        // This value consists only of serializable strings and tagged operations.
        let request =
            serde_json::json!({ "id": id, "method": "terminal.transfer", "params": operation })
                .to_string();
        (
            id,
            crate::protocol::ClientMessage::ClientShellEndpointRequest {
                boot_id: owner.boot_id.clone(),
                request,
            },
        )
    }

    fn notify_cancel(
        &mut self,
        owner: &Owner,
        id: &str,
        message: &str,
        endpoints: &mut EndpointRegistry,
    ) {
        if !endpoints.accepts(&owner.endpoint_id, owner.generation) {
            return;
        }
        let (_, request) = self.request(
            owner,
            TransferOperation::Cancel {
                terminal_id: owner.terminal_id.clone(),
                session_id: id.to_owned(),
                message: message.to_owned(),
            },
        );
        endpoints.send_to(&owner.endpoint_id, &request);
    }

    fn retire(
        &mut self,
        id: &str,
        error: Option<&str>,
        endpoints: &mut EndpointRegistry,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let Some(route) = self.routes.get_mut(id).filter(|route| !route.retired) else {
            return Ok(());
        };
        route.retired = true;
        route.touched = Instant::now();
        let owner = route.owner.clone();
        self.retain_pending(|pending| pending.session_id != id);
        if let Some(message) = error {
            self.notify_cancel(&owner, id, message, endpoints);
        }
        output.write_all(&encode_cancel(id))?;
        output.flush()
    }

    pub(super) fn handle_control(
        &mut self,
        control: TransferControl,
        endpoint_id: ClientEndpointId,
        generation: u64,
        active: bool,
        endpoints: &mut EndpointRegistry,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let Some(command) = control.decode_command() else {
            return Ok(());
        };
        let Some((action, id)) = parse_action_and_id(&command) else {
            return Ok(());
        };
        let owner = Owner {
            endpoint_id,
            generation,
            boot_id: control.boot_id.clone(),
            terminal_id: control.terminal_id.clone(),
        };
        if control.retire {
            // Control messages can overtake queued transfer data, including the start.
            if !self.routes.contains_key(&id) && self.routes.len() < MAX_TRANSFER_SESSIONS {
                self.routes.insert(
                    id.clone(),
                    TransferRoute {
                        owner: owner.clone(),
                        touched: Instant::now(),
                        finishing: false,
                        retired: true,
                    },
                );
            }
            if self.routes.get(&id).is_some_and(|route| {
                route
                    .owner
                    .matches(&owner.endpoint_id, generation, &control)
            }) {
                self.retire(&id, None, endpoints, output)?;
            }
            return Ok(());
        }
        if matches!(action.as_str(), "send" | "receive") {
            if !active
                || self.routes.contains_key(&id)
                || self.routes.len() >= MAX_TRANSFER_SESSIONS
            {
                self.notify_cancel(
                    &owner,
                    &id,
                    "outer transfer id is busy or endpoint is inactive",
                    endpoints,
                );
                return Ok(());
            }
            self.routes.insert(
                id.clone(),
                TransferRoute {
                    owner: owner.clone(),
                    touched: Instant::now(),
                    finishing: false,
                    retired: false,
                },
            );
        }
        let Some(route) = self.routes.get_mut(&id) else {
            return Ok(());
        };
        if route.retired
            || !route
                .owner
                .matches(&owner.endpoint_id, generation, &control)
        {
            return Ok(());
        }
        route.touched = Instant::now();
        route.finishing |= matches!(action.as_str(), "finish" | "cancel");
        output.write_all(&command)?;
        output.flush()
    }

    /// Forwards one host reply. The stdin reader acquired `command.len()` bytes of
    /// window space for it; that space is released here unless the reply is retained
    /// awaiting acknowledgement.
    pub(super) fn handle_input(
        &mut self,
        command: &[u8],
        endpoints: &mut EndpointRegistry,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let retained = self.forward_input(command, endpoints, output);
        if !matches!(retained, Ok(true)) {
            self.window.release(command.len());
        }
        retained.map(|_| ())
    }

    /// Returns whether the reply is retained as pending.
    fn forward_input(
        &mut self,
        command: &[u8],
        endpoints: &mut EndpointRegistry,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        let Some((_, id)) = parse_action_and_id(command) else {
            return Ok(false);
        };
        if !terminal_response(command, &id) {
            return Ok(false);
        }
        let Some(route) = self.routes.get(&id).filter(|route| !route.retired) else {
            return Ok(false);
        };
        let owner = route.owner.clone();
        if !endpoints.accepts(&owner.endpoint_id, owner.generation)
            || self.pending.len() >= MAX_PENDING_REPLIES
        {
            self.retire(
                &id,
                Some("transfer response connection is unavailable or congested"),
                endpoints,
                output,
            )?;
            return Ok(false);
        }
        let (request_id, request) = self.request(
            &owner,
            TransferOperation::Reply {
                terminal_id: owner.terminal_id.clone(),
                session_id: id.clone(),
                data: base64::engine::general_purpose::STANDARD.encode(command),
            },
        );
        if endpoints.send_to(&owner.endpoint_id, &request) == EndpointSendOutcome::NotSent {
            // A failed send revokes the endpoint connection, so there is no lane left
            // to notify the server; it aborts the program when it sees the disconnect.
            self.retire(&id, None, endpoints, output)?;
            return Ok(false);
        }
        self.pending.insert(
            request_id,
            PendingReply {
                owner,
                session_id: id.clone(),
                sent: Instant::now(),
                response: Vec::new(),
                window_bytes: command.len(),
            },
        );
        if let Some(route) = self.routes.get_mut(&id) {
            route.touched = Instant::now();
            route.retired |= session_error(command);
        }
        Ok(true)
    }

    pub(super) fn has_response(&self, request_id: &str) -> bool {
        // Includes cancellation acknowledgements, which need no retained request state.
        request_id.starts_with("terminal-transfer-")
    }

    pub(super) fn handle_response(
        &mut self,
        origin: (&ClientEndpointId, u64, &str),
        request_id: &str,
        final_chunk: bool,
        data: &[u8],
        endpoints: &mut EndpointRegistry,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let (endpoint_id, generation, boot_id) = origin;
        let Some(pending) = self.pending.get_mut(request_id) else {
            return Ok(());
        };
        if pending.owner.endpoint_id != *endpoint_id
            || pending.owner.generation != generation
            || pending.owner.boot_id != boot_id
        {
            return Ok(());
        }
        if pending.response.len().saturating_add(data.len()) <= 4096 {
            pending.response.extend_from_slice(data);
            if !final_chunk {
                return Ok(());
            }
            if serde_json::from_slice::<serde_json::Value>(&pending.response)
                .ok()
                .is_some_and(|value| {
                    value.get("id").and_then(|id| id.as_str()) == Some(request_id)
                        && value.get("result").is_some()
                        && value.get("error").is_none()
                })
            {
                self.remove_pending(request_id);
                return Ok(());
            }
        }
        let id = pending.session_id.clone();
        tracing::warn!("terminal transfer reply was rejected by its endpoint");
        self.remove_pending(request_id);
        self.retire(
            &id,
            Some("transfer response rejected by server"),
            endpoints,
            output,
        )
    }

    pub(super) fn maintain(
        &mut self,
        now: Instant,
        endpoints: &mut EndpointRegistry,
        output: &mut impl Write,
    ) -> io::Result<()> {
        if self.routes.is_empty() {
            return Ok(());
        }
        let stale: Vec<_> = self
            .routes
            .iter()
            .filter_map(|(id, route)| {
                (!route.retired
                    && (!endpoints.accepts(&route.owner.endpoint_id, route.owner.generation)
                        || now.saturating_duration_since(route.touched)
                            >= if route.finishing {
                                TRANSFER_DRAIN_TIMEOUT
                            } else {
                                TRANSFER_IDLE_TIMEOUT
                            }))
                .then_some((id.clone(), route.finishing))
            })
            .collect();
        for (id, finished) in stale {
            self.retire(
                &id,
                (!finished).then_some("transfer endpoint disconnected or timed out"),
                endpoints,
                output,
            )?;
        }
        let overdue: Vec<_> = self
            .pending
            .values()
            .filter(|pending| now.saturating_duration_since(pending.sent) >= REPLY_TIMEOUT)
            .map(|pending| pending.session_id.clone())
            .collect();
        for id in overdue {
            self.retire(
                &id,
                Some("transfer response acknowledgement timed out"),
                endpoints,
                output,
            )?;
        }
        self.routes.retain(|_, route| {
            !route.retired || now.saturating_duration_since(route.touched) < TRANSFER_DRAIN_TIMEOUT
        });
        let routes = &self.routes;
        let window = &self.window;
        self.pending.retain(|_, pending| {
            let kept = routes.contains_key(&pending.session_id)
                && now.saturating_duration_since(pending.sent) < REPLY_TIMEOUT;
            if !kept {
                window.release(pending.window_bytes);
            }
            kept
        });
        Ok(())
    }
}

impl Drop for ClientTransferState {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let mut output = io::stdout().lock();
            for (id, route) in &self.routes {
                if !route.retired {
                    let _ = output.write_all(&encode_cancel(id));
                }
            }
            let _ = output.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::endpoint::{EndpointNegotiation, EndpointTransport, ProfileId};
    use super::*;
    use crate::protocol::ClientMessage;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<ClientMessage>>>);
    impl EndpointTransport for Capture {
        fn send(&mut self, message: &ClientMessage) -> io::Result<()> {
            self.0.lock().unwrap().push(message.clone());
            Ok(())
        }
    }
    fn remote() -> ClientEndpointId {
        ClientEndpointId::Ssh(ProfileId::parse("0123456789abcdef0123456789abcdef").unwrap())
    }
    fn start(state: &mut ClientTransferState, registry: &mut EndpointRegistry, out: &mut Vec<u8>) {
        state
            .handle_control(
                TransferControl::new("boot", "term", b"\x1b]5113;ac=send;id=s;pw=sha256:keep\x07"),
                ClientEndpointId::Local,
                1,
                true,
                registry,
                out,
            )
            .unwrap();
    }

    #[test]
    fn terminal_transfer_pins_replies_across_focus_and_rejects_endpoint_collision() {
        let local = Capture::default();
        let other = Capture::default();
        let mut registry = EndpointRegistry::new(local.clone(), 1, EndpointNegotiation::default());
        registry.insert(
            remote(),
            other.clone(),
            2,
            EndpointNegotiation::default(),
            true,
        );
        let mut state = ClientTransferState::default();
        let mut out = Vec::new();
        start(&mut state, &mut registry, &mut out);
        assert!(out
            .windows(b"pw=sha256:keep\x07".len())
            .any(|bytes| bytes == b"pw=sha256:keep\x07"));
        registry.set_surface_active(&ClientEndpointId::Local, false);
        let before = out.clone();
        state
            .handle_control(
                TransferControl::new("other", "otherterm", b"\x1b]5113;ac=receive;id=s\x07"),
                remote(),
                2,
                true,
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert_eq!(out, before, "colliding start must never reach host");
        assert!(
            matches!(&other.0.lock().unwrap()[0], ClientMessage::ClientShellEndpointRequest { request, .. } if request.contains("cancel"))
        );
        state
            .handle_input(
                b"\x1b]5113;ac=status;id=s;st=T0s=\x07",
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert_eq!(local.0.lock().unwrap().len(), 1);
        assert_eq!(state.pending.len(), 1);
        registry.insert(
            ClientEndpointId::Local,
            local.clone(),
            3,
            EndpointNegotiation::default(),
            true,
        );
        state
            .handle_input(
                b"\x1b]5113;ac=data;id=s;d=YWJj\x07",
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert_eq!(
            local.0.lock().unwrap().len(),
            1,
            "old host reply must not reach new generation"
        );
        assert!(out.ends_with(&encode_cancel("s")));
        assert!(state.pending.is_empty());
    }

    #[test]
    fn terminal_transfer_reply_errors_and_pending_limit_abort_observably() {
        let transport = Capture::default();
        let mut registry =
            EndpointRegistry::new(transport.clone(), 1, EndpointNegotiation::default());
        let mut state = ClientTransferState::default();
        let mut out = Vec::new();
        start(&mut state, &mut registry, &mut out);
        let response = b"\x1b]5113;ac=status;id=s;st=T0s=\x07";
        state
            .handle_input(response, &mut registry, &mut out)
            .unwrap();
        let id = state.pending.keys().next().unwrap().clone();
        let error =
            serde_json::json!({"id":id,"error":{"code":"transfer_backpressure"}}).to_string();
        state
            .handle_response(
                (&ClientEndpointId::Local, 1, "boot"),
                &id,
                true,
                error.as_bytes(),
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert!(out.ends_with(&encode_cancel("s")));
        assert!(state.routes["s"].retired);
        assert!(transport.0.lock().unwrap().len() >= 2);
        let mut state = ClientTransferState::default();
        start(&mut state, &mut registry, &mut out);
        for _ in 0..=MAX_PENDING_REPLIES {
            state
                .handle_input(response, &mut registry, &mut out)
                .unwrap();
        }
        assert!(state.pending.is_empty());
        assert!(state.routes["s"].retired);
    }

    #[test]
    fn terminal_transfer_window_blocks_reader_until_replies_are_acknowledged() {
        let window = TransferWindow::default();
        for _ in 0..MAX_IN_FLIGHT_REPLIES {
            assert!(window.acquire_within(1, Duration::ZERO));
        }
        assert!(
            !window.acquire_within(1, Duration::from_millis(10)),
            "a full window must hold the reader back"
        );
        window.release(1);
        window.release(1);
        assert!(window.acquire_within(1, Duration::ZERO));

        let window = TransferWindow::default();
        assert!(
            window.acquire_within(MAX_IN_FLIGHT_BYTES * 2, Duration::ZERO),
            "an empty window admits one oversized reply"
        );
        let waiter = {
            let window = window.clone();
            std::thread::spawn(move || window.acquire_within(1, Duration::from_secs(10)))
        };
        std::thread::sleep(Duration::from_millis(20));
        window.release(MAX_IN_FLIGHT_BYTES * 2);
        assert!(waiter.join().unwrap(), "release wakes the blocked reader");
        assert_eq!(window.in_flight(), (1, 1));
    }

    #[test]
    fn terminal_transfer_window_space_returns_on_ack_drop_and_retirement() {
        let transport = Capture::default();
        let mut registry =
            EndpointRegistry::new(transport.clone(), 1, EndpointNegotiation::default());
        let mut state = ClientTransferState::default();
        let mut out = Vec::new();
        start(&mut state, &mut registry, &mut out);
        let data = b"\x1b]5113;ac=data;id=s;fid=0;d=YWJj\x07";
        let input = |state: &mut ClientTransferState,
                     registry: &mut EndpointRegistry,
                     out: &mut Vec<u8>,
                     command: &[u8]| {
            state.window.acquire_within(command.len(), Duration::ZERO);
            state.handle_input(command, registry, out).unwrap();
        };

        input(&mut state, &mut registry, &mut out, data);
        assert_eq!(state.window.in_flight(), (1, data.len()));
        let id = state.pending.keys().next().unwrap().clone();
        let ok = serde_json::json!({"id":id,"result":{}}).to_string();
        state
            .handle_response(
                (&ClientEndpointId::Local, 1, "boot"),
                &id,
                true,
                ok.as_bytes(),
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert_eq!(state.window.in_flight(), (0, 0), "acknowledged");

        input(
            &mut state,
            &mut registry,
            &mut out,
            b"\x1b]5113;ac=data;id=other\x07",
        );
        assert_eq!(state.window.in_flight(), (0, 0), "unrouted reply dropped");

        input(&mut state, &mut registry, &mut out, data);
        input(&mut state, &mut registry, &mut out, data);
        assert_eq!(state.window.in_flight().0, 2);
        state
            .maintain(
                Instant::now() + REPLY_TIMEOUT + Duration::from_secs(1),
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert!(out.ends_with(&encode_cancel("s")));
        assert_eq!(state.window.in_flight(), (0, 0), "retired");
    }

    #[test]
    fn terminal_transfer_finish_and_cancel_keep_late_replies_out_of_new_sessions() {
        let mut registry =
            EndpointRegistry::new(Capture::default(), 1, EndpointNegotiation::default());
        let mut state = ClientTransferState::default();
        let mut out = Vec::new();
        start(&mut state, &mut registry, &mut out);
        state
            .handle_control(
                TransferControl::new("boot", "term", b"\x1b]5113;ac=finish;id=s\x07"),
                ClientEndpointId::Local,
                1,
                false,
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert!(!state.routes["s"].retired);
        state
            .handle_input(
                &crate::terminal_transfer::encode_failure("s", "EIO:late commit error"),
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert_eq!(
            state.pending.len(),
            1,
            "late finish error still reaches original process"
        );
        assert!(state.routes["s"].retired);
        state
            .maintain(
                Instant::now() + TRANSFER_DRAIN_TIMEOUT + Duration::from_secs(1),
                &mut registry,
                &mut out,
            )
            .unwrap();
        assert!(state.routes.is_empty());
        assert!(state.pending.is_empty());
    }

    #[test]
    fn terminal_transfer_retirement_overtaking_queued_start_cannot_reopen_host_session() {
        let mut registry =
            EndpointRegistry::new(Capture::default(), 1, EndpointNegotiation::default());
        let mut state = ClientTransferState::default();
        let mut out = Vec::new();
        let mut control = TransferControl::new("boot", "term", &encode_cancel("s"));
        control.retire = true;
        state
            .handle_control(
                control,
                ClientEndpointId::Local,
                1,
                true,
                &mut registry,
                &mut out,
            )
            .unwrap();
        start(&mut state, &mut registry, &mut out);
        assert!(
            out.is_empty(),
            "priority cancellation must prevent an earlier queued start reaching host"
        );
        assert!(state.routes["s"].retired);
    }
}
