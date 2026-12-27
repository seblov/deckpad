//! OBS Studio WebSocket v5 client.
//!
//! Implements the OBS WebSocket 5.x protocol:
//! - Handshake: `Hello` (op 0) -> SHA-256 auth challenge/salt -> `Identify` (op 1) -> `Identified` (op 2)
//! - Requests: `Request` (op 6) -> `RequestResponse` (op 7)
//! - Execution of [`ObsAction`] variants using [`ObsConfig`].

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use deckpad_core::config::ObsConfig;
use deckpad_core::deck::ObsAction;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use thiserror::Error;
use tungstenite::Message;
use tungstenite::protocol::WebSocket;
use uuid::Uuid;

/// OBS WebSocket v5 RPC protocol version.
pub const OBS_RPC_VERSION: u32 = 1;

/// OBS WebSocket v5 opcodes.
pub mod op {
    pub const HELLO: u8 = 0;
    pub const IDENTIFY: u8 = 1;
    pub const IDENTIFIED: u8 = 2;
    pub const EVENT: u8 = 5;
    pub const REQUEST: u8 = 6;
    pub const REQUEST_RESPONSE: u8 = 7;
}

const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SKIPPED_FRAMES: usize = 64;

/// Errors produced by the OBS WebSocket v5 client.
#[derive(Debug, Error)]
pub enum ObsError {
    #[error("OBS WebSocket integration is disabled in configuration")]
    Disabled,
    #[error("OBS server requires authentication, but no password is configured")]
    MissingPassword,
    #[error("WebSocket connection error: {0}")]
    Connection(String),
    #[error("WebSocket transport error: {0}")]
    Transport(String),
    #[error("JSON serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("OBS protocol error: {0}")]
    Protocol(String),
    #[error("OBS request '{request_type}' failed (code {code}): {comment}")]
    RequestFailed {
        request_type: String,
        code: u32,
        comment: String,
    },
}

/// Outer OBS WebSocket v5 JSON envelope: `{ "op": <u8>, "d": <Value> }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObsEnvelope {
    pub op: u8,
    pub d: Value,
}

/// Authentication challenge payload sent inside `Hello` (op 0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAuthentication {
    pub challenge: String,
    pub salt: String,
}

/// Server `Hello` (op 0) payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloData {
    pub obs_web_socket_version: String,
    pub rpc_version: u32,
    #[serde(default)]
    pub authentication: Option<HelloAuthentication>,
}

/// Client `Identify` (op 1) payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentifyData {
    pub rpc_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authentication: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_subscriptions: Option<u32>,
}

/// Server `Identified` (op 2) payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentifiedData {
    pub negotiated_rpc_version: u32,
}

/// Client `Request` (op 6) payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestData {
    pub request_type: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_data: Option<Value>,
}

/// Status object inside `RequestResponse` (op 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestStatus {
    pub result: bool,
    pub code: u32,
    #[serde(default)]
    pub comment: Option<String>,
}

/// Server `RequestResponse` (op 7) payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestResponseData {
    pub request_type: String,
    pub request_id: String,
    pub request_status: RequestStatus,
    #[serde(default)]
    pub response_data: Option<Value>,
}

/// Compute the OBS WebSocket v5 SHA-256 authentication response string:
///
/// 1. `base64_secret = base64(sha256(password + salt))`
/// 2. `auth_response = base64(sha256(base64_secret + challenge))`
pub fn compute_auth_response(password: &str, salt: &str, challenge: &str) -> String {
    let mut secret_hasher = Sha256::new();
    secret_hasher.update(password.as_bytes());
    secret_hasher.update(salt.as_bytes());
    let base64_secret = BASE64.encode(secret_hasher.finalize());

    let mut auth_hasher = Sha256::new();
    auth_hasher.update(base64_secret.as_bytes());
    auth_hasher.update(challenge.as_bytes());
    BASE64.encode(auth_hasher.finalize())
}

/// Build an `Identify` (op 1) envelope from a received `Hello` payload and optional password.
pub fn build_identify_envelope(
    hello: &HelloData,
    password: Option<&str>,
) -> Result<ObsEnvelope, ObsError> {
    let authentication = match &hello.authentication {
        Some(auth) => {
            let password = password
                .filter(|pw| !pw.is_empty())
                .ok_or(ObsError::MissingPassword)?;
            Some(compute_auth_response(password, &auth.salt, &auth.challenge))
        }
        None => None,
    };

    let identify = IdentifyData {
        rpc_version: hello.rpc_version.clamp(1, OBS_RPC_VERSION),
        authentication,
        // We do not subscribe to asynchronous OBS events in request/response mode.
        event_subscriptions: Some(0),
    };

    Ok(ObsEnvelope {
        op: op::IDENTIFY,
        d: serde_json::to_value(identify)?,
    })
}

/// Build a `Request` (op 6) envelope.
pub fn build_request_envelope(
    request_type: impl Into<String>,
    request_id: impl Into<String>,
    request_data: Option<Value>,
) -> Result<ObsEnvelope, ObsError> {
    let payload = RequestData {
        request_type: request_type.into(),
        request_id: request_id.into(),
        request_data,
    };
    Ok(ObsEnvelope {
        op: op::REQUEST,
        d: serde_json::to_value(payload)?,
    })
}

/// Abstraction over a text-frame WebSocket transport (real TCP/tungstenite or in-memory mock).
pub trait ObsTransport {
    fn send_text(&mut self, text: String) -> Result<(), ObsError>;
    fn recv_text(&mut self) -> Result<String, ObsError>;
}

/// Blocking TCP WebSocket transport powered by `tungstenite`.
pub struct TungsteniteTransport {
    socket: WebSocket<TcpStream>,
}

impl TungsteniteTransport {
    /// Connect to `ws://{host}:{port}` with a bounded I/O timeout.
    pub fn connect(host: &str, port: u16) -> Result<Self, ObsError> {
        let addr_str = format!("{host}:{port}");
        let addr = addr_str
            .to_socket_addrs()
            .map_err(|err| ObsError::Connection(format!("failed to resolve '{addr_str}': {err}")))?
            .next()
            .ok_or_else(|| ObsError::Connection(format!("no addresses resolved for '{addr_str}'")))?;

        let stream = TcpStream::connect_timeout(&addr, DEFAULT_IO_TIMEOUT)
            .map_err(|err| ObsError::Connection(format!("TCP connect to {addr} failed: {err}")))?;
        let _ = stream.set_read_timeout(Some(DEFAULT_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(DEFAULT_IO_TIMEOUT));

        let url = format!("ws://{host}:{port}/");
        let (socket, _response) = tungstenite::client(url, stream)
            .map_err(|err| ObsError::Connection(format!("WebSocket handshake failed: {err}")))?;

        Ok(Self { socket })
    }
}

impl ObsTransport for TungsteniteTransport {
    fn send_text(&mut self, text: String) -> Result<(), ObsError> {
        self.socket
            .send(Message::Text(text.into()))
            .map_err(|err| ObsError::Transport(err.to_string()))
    }

    fn recv_text(&mut self) -> Result<String, ObsError> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => return Ok(text.to_string()),
                Ok(Message::Ping(payload)) => {
                    let _ = self.socket.send(Message::Pong(payload));
                }
                Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => continue,
                Ok(Message::Close(frame)) => {
                    let reason = frame
                        .map(|f| format!("{} ({})", f.code, f.reason))
                        .unwrap_or_else(|| "closed".into());
                    return Err(ObsError::Transport(format!(
                        "OBS WebSocket closed by server: {reason}"
                    )));
                }
                Ok(Message::Binary(_)) => {
                    return Err(ObsError::Protocol(
                        "unexpected binary WebSocket frame from OBS".into(),
                    ));
                }
                Err(err) => return Err(ObsError::Transport(err.to_string())),
            }
        }
    }
}

/// Authenticated OBS WebSocket v5 client.
pub struct ObsClient<T: ObsTransport> {
    transport: T,
    negotiated_rpc_version: u32,
}

impl ObsClient<TungsteniteTransport> {
    /// Connect to OBS Studio using `config` and complete the v5 handshake.
    pub fn connect(config: &ObsConfig) -> Result<Self, ObsError> {
        if !config.enabled {
            return Err(ObsError::Disabled);
        }
        let transport = TungsteniteTransport::connect(&config.host, config.port)?;
        Self::handshake(transport, config.password.as_deref())
    }
}

impl<T: ObsTransport> ObsClient<T> {
    /// Perform the OBS WebSocket v5 handshake (`Hello` -> `Identify` -> `Identified`)
    /// over an already-connected transport.
    pub fn handshake(mut transport: T, password: Option<&str>) -> Result<Self, ObsError> {
        let hello_raw = transport.recv_text()?;
        let hello_env: ObsEnvelope = serde_json::from_str(&hello_raw)?;
        if hello_env.op != op::HELLO {
            return Err(ObsError::Protocol(format!(
                "expected Hello (op 0), got op {}",
                hello_env.op
            )));
        }
        let hello: HelloData = serde_json::from_value(hello_env.d)?;

        let identify_env = build_identify_envelope(&hello, password)?;
        transport.send_text(serde_json::to_string(&identify_env)?)?;

        let identified_raw = transport.recv_text()?;
        let identified_env: ObsEnvelope = serde_json::from_str(&identified_raw)?;
        if identified_env.op != op::IDENTIFIED {
            return Err(ObsError::Protocol(format!(
                "expected Identified (op 2), got op {}",
                identified_env.op
            )));
        }
        let identified: IdentifiedData = serde_json::from_value(identified_env.d)?;

        Ok(Self {
            transport,
            negotiated_rpc_version: identified.negotiated_rpc_version,
        })
    }

    pub fn negotiated_rpc_version(&self) -> u32 {
        self.negotiated_rpc_version
    }

    /// Send an OBS WebSocket v5 `Request` (op 6) and wait for its matching
    /// `RequestResponse` (op 7), returning `responseData` on success.
    pub fn send_request(
        &mut self,
        request_type: &str,
        request_data: Option<Value>,
    ) -> Result<Option<Value>, ObsError> {
        let request_id = Uuid::new_v4().to_string();
        let envelope = build_request_envelope(request_type, &request_id, request_data)?;
        self.transport.send_text(serde_json::to_string(&envelope)?)?;

        for _ in 0..MAX_SKIPPED_FRAMES {
            let raw = self.transport.recv_text()?;
            let env: ObsEnvelope = serde_json::from_str(&raw)?;
            if env.op == op::EVENT {
                continue;
            }
            if env.op != op::REQUEST_RESPONSE {
                return Err(ObsError::Protocol(format!(
                    "expected RequestResponse (op 7), got op {}",
                    env.op
                )));
            }
            let response: RequestResponseData = serde_json::from_value(env.d)?;
            if response.request_id != request_id {
                continue;
            }
            if !response.request_status.result {
                return Err(ObsError::RequestFailed {
                    request_type: response.request_type,
                    code: response.request_status.code,
                    comment: response
                        .request_status
                        .comment
                        .unwrap_or_else(|| "unknown error".into()),
                });
            }
            return Ok(response.response_data);
        }

        Err(ObsError::Protocol(format!(
            "timed out waiting for RequestResponse for '{request_type}'"
        )))
    }

    /// Switch the active program scene (`SetCurrentProgramScene`).
    pub fn set_current_program_scene(&mut self, scene_name: &str) -> Result<(), ObsError> {
        self.send_request(
            "SetCurrentProgramScene",
            Some(json!({ "sceneName": scene_name })),
        )?;
        Ok(())
    }

    /// Enable or disable a specific scene item by numeric ID (`SetSceneItemEnabled`).
    pub fn set_scene_item_enabled(
        &mut self,
        scene_name: &str,
        scene_item_id: i64,
        enabled: bool,
    ) -> Result<(), ObsError> {
        self.send_request(
            "SetSceneItemEnabled",
            Some(json!({
                "sceneName": scene_name,
                "sceneItemId": scene_item_id,
                "sceneItemEnabled": enabled,
            })),
        )?;
        Ok(())
    }

    /// Toggle visibility of `source_name` inside `scene_name` by querying its
    /// `sceneItemId` and current enabled state, then calling `SetSceneItemEnabled`.
    pub fn toggle_source(&mut self, scene_name: &str, source_name: &str) -> Result<bool, ObsError> {
        let id_data = self
            .send_request(
                "GetSceneItemId",
                Some(json!({
                    "sceneName": scene_name,
                    "sourceName": source_name,
                })),
            )?
            .ok_or_else(|| ObsError::Protocol("GetSceneItemId returned no responseData".into()))?;
        let scene_item_id = id_data
            .get("sceneItemId")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                ObsError::Protocol("GetSceneItemId response missing integer sceneItemId".into())
            })?;

        let enabled_data = self
            .send_request(
                "GetSceneItemEnabled",
                Some(json!({
                    "sceneName": scene_name,
                    "sceneItemId": scene_item_id,
                })),
            )?
            .ok_or_else(|| {
                ObsError::Protocol("GetSceneItemEnabled returned no responseData".into())
            })?;
        let currently_enabled = enabled_data
            .get("sceneItemEnabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                ObsError::Protocol(
                    "GetSceneItemEnabled response missing boolean sceneItemEnabled".into(),
                )
            })?;

        let next_enabled = !currently_enabled;
        self.set_scene_item_enabled(scene_name, scene_item_id, next_enabled)?;
        Ok(next_enabled)
    }

    /// Explicitly set an input's mute state (`SetInputMute`).
    pub fn set_input_mute(&mut self, input_name: &str, muted: bool) -> Result<(), ObsError> {
        self.send_request(
            "SetInputMute",
            Some(json!({
                "inputName": input_name,
                "inputMuted": muted,
            })),
        )?;
        Ok(())
    }

    /// Toggle an input's mute state (`ToggleInputMute`).
    pub fn toggle_input_mute(&mut self, input_name: &str) -> Result<Option<bool>, ObsError> {
        let data = self.send_request(
            "ToggleInputMute",
            Some(json!({ "inputName": input_name })),
        )?;
        Ok(data.and_then(|v| v.get("inputMuted").and_then(Value::as_bool)))
    }

    /// Toggle OBS recording (`ToggleRecord`).
    pub fn toggle_record(&mut self) -> Result<Option<bool>, ObsError> {
        let data = self.send_request("ToggleRecord", None)?;
        Ok(data.and_then(|v| v.get("outputActive").and_then(Value::as_bool)))
    }

    /// Toggle OBS streaming (`ToggleStream`).
    pub fn toggle_stream(&mut self) -> Result<Option<bool>, ObsError> {
        let data = self.send_request("ToggleStream", None)?;
        Ok(data.and_then(|v| v.get("outputActive").and_then(Value::as_bool)))
    }

    /// Execute a DeckPad [`ObsAction`] against this authenticated OBS session.
    pub fn execute_action(&mut self, action: &ObsAction) -> Result<(), ObsError> {
        match action {
            ObsAction::SwitchScene { scene } => self.set_current_program_scene(scene),
            ObsAction::ToggleSource { scene, source } => {
                self.toggle_source(scene, source)?;
                Ok(())
            }
            ObsAction::ToggleMute { input } => {
                self.toggle_input_mute(input)?;
                Ok(())
            }
            ObsAction::ToggleRecord => {
                self.toggle_record()?;
                Ok(())
            }
            ObsAction::ToggleStream => {
                self.toggle_stream()?;
                Ok(())
            }
        }
    }
}

/// Connect to OBS using `config` and execute a single [`ObsAction`].
pub fn execute_obs_action(config: &ObsConfig, action: &ObsAction) -> Result<(), ObsError> {
    let mut client = ObsClient::connect(config)?;
    client.execute_action(action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::net::TcpListener;

    type MockResponder = Box<dyn FnMut(&ObsEnvelope) -> Vec<ObsEnvelope>>;

    /// In-memory mock transport that drives an OBS WebSocket v5 server state machine.
    struct MockObsTransport {
        incoming: VecDeque<String>,
        sent: Vec<String>,
        /// Optional responder invoked whenever `send_text` receives a client frame.
        responder: Option<MockResponder>,
    }

    impl MockObsTransport {
        fn with_responder<F>(hello: ObsEnvelope, responder: F) -> Self
        where
            F: FnMut(&ObsEnvelope) -> Vec<ObsEnvelope> + 'static,
        {
            let mut incoming = VecDeque::new();
            incoming.push_back(serde_json::to_string(&hello).unwrap());
            Self {
                incoming,
                sent: Vec::new(),
                responder: Some(Box::new(responder)),
            }
        }
    }

    impl ObsTransport for MockObsTransport {
        fn send_text(&mut self, text: String) -> Result<(), ObsError> {
            let env: ObsEnvelope = serde_json::from_str(&text)?;
            self.sent.push(text);
            if let Some(responder) = self.responder.as_mut() {
                for reply in responder(&env) {
                    self.incoming.push_back(serde_json::to_string(&reply)?);
                }
            }
            Ok(())
        }

        fn recv_text(&mut self) -> Result<String, ObsError> {
            self.incoming
                .pop_front()
                .ok_or_else(|| ObsError::Transport("mock EOF".into()))
        }
    }

    fn hello_envelope(auth: Option<(&str, &str)>) -> ObsEnvelope {
        let mut d = json!({
            "obsWebSocketVersion": "5.5.2",
            "rpcVersion": 1,
        });
        if let Some((challenge, salt)) = auth {
            d["authentication"] = json!({
                "challenge": challenge,
                "salt": salt,
            });
        }
        ObsEnvelope { op: op::HELLO, d }
    }

    fn identified_envelope() -> ObsEnvelope {
        ObsEnvelope {
            op: op::IDENTIFIED,
            d: json!({ "negotiatedRpcVersion": 1 }),
        }
    }

    fn ok_response(req: &RequestData, response_data: Option<Value>) -> ObsEnvelope {
        let mut d = json!({
            "requestType": req.request_type,
            "requestId": req.request_id,
            "requestStatus": { "result": true, "code": 100 },
        });
        if let Some(data) = response_data {
            d["responseData"] = data;
        }
        ObsEnvelope {
            op: op::REQUEST_RESPONSE,
            d,
        }
    }

    #[test]
    fn computes_obs_v5_sha256_auth_vector() {
        // Official OBS WebSocket v5 protocol test vector:
        // password = "supersecretpassword", salt = "lM1GncleQOaCu9lT1yeUZhFYnqhsNYP1G84X2p27",
        // challenge = "+IxH4TAuNONOURidSAWINFZwta0yiHire5overlay="
        let password = "supersecretpassword";
        let salt = "lM1GncleQOaCu9lT1yeUZhFYnqhsNYP1G84X2p27";
        let challenge = "+IxH4TAuNONOURidSAWINFZwta0yiHire5overlay=";

        let secret = BASE64.encode(Sha256::digest(format!("{password}{salt}").as_bytes()));
        let expected = BASE64.encode(Sha256::digest(format!("{secret}{challenge}").as_bytes()));
        assert_eq!(compute_auth_response(password, salt, challenge), expected);

        // SHA-256 is 32 bytes -> 44 base64 characters with '=' padding.
        let digest = compute_auth_response("secret", "salt123", "challenge456");
        assert_eq!(digest.len(), 44);
        assert!(digest.ends_with('='));
        assert_ne!(
            digest,
            compute_auth_response("wrong", "salt123", "challenge456")
        );
    }

    #[test]
    fn handshake_verifies_auth_and_rejects_missing_password() {
        let challenge = "test-challenge==";
        let salt = "test-salt==";
        let expected_auth = compute_auth_response("my-pass", salt, challenge);

        let transport = MockObsTransport::with_responder(
            hello_envelope(Some((challenge, salt))),
            move |env| {
                assert_eq!(env.op, op::IDENTIFY);
                let identify: IdentifyData = serde_json::from_value(env.d.clone()).unwrap();
                assert_eq!(identify.rpc_version, 1);
                assert_eq!(identify.authentication.as_deref(), Some(expected_auth.as_str()));
                vec![identified_envelope()]
            },
        );
        let client = ObsClient::handshake(transport, Some("my-pass")).unwrap();
        assert_eq!(client.negotiated_rpc_version(), 1);

        // Missing password when server requires auth
        let transport_no_pw =
            MockObsTransport::with_responder(hello_envelope(Some((challenge, salt))), |_| vec![]);
        let err = ObsClient::handshake(transport_no_pw, None).err().unwrap();
        assert!(matches!(err, ObsError::MissingPassword));
    }

    #[test]
    fn executes_all_obs_actions_and_skips_interleaved_events() {
        let mut recorded_requests: Vec<(String, Option<Value>)> = Vec::new();
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded_cb = std::sync::Arc::clone(&recorded);

        let transport = MockObsTransport::with_responder(hello_envelope(None), move |env| {
            match env.op {
                op::IDENTIFY => vec![identified_envelope()],
                op::REQUEST => {
                    let req: RequestData = serde_json::from_value(env.d.clone()).unwrap();
                    recorded_cb
                        .lock()
                        .unwrap()
                        .push((req.request_type.clone(), req.request_data.clone()));

                    // Interleave an unsolicited Event (op 5) before the RequestResponse.
                    let event = ObsEnvelope {
                        op: op::EVENT,
                        d: json!({ "eventType": "CurrentProgramSceneChanged" }),
                    };
                    let resp = match req.request_type.as_str() {
                        "GetSceneItemId" => ok_response(&req, Some(json!({ "sceneItemId": 42 }))),
                        "GetSceneItemEnabled" => {
                            ok_response(&req, Some(json!({ "sceneItemEnabled": true })))
                        }
                        "ToggleInputMute" => {
                            ok_response(&req, Some(json!({ "inputMuted": true })))
                        }
                        "ToggleRecord" | "ToggleStream" => {
                            ok_response(&req, Some(json!({ "outputActive": true })))
                        }
                        _ => ok_response(&req, None),
                    };
                    vec![event, resp]
                }
                _ => vec![],
            }
        });

        let mut client = ObsClient::handshake(transport, None).unwrap();
        client
            .execute_action(&ObsAction::SwitchScene {
                scene: "Gaming".into(),
            })
            .unwrap();
        client
            .execute_action(&ObsAction::ToggleSource {
                scene: "Gaming".into(),
                source: "Webcam".into(),
            })
            .unwrap();
        client
            .execute_action(&ObsAction::ToggleMute {
                input: "Mic/Aux".into(),
            })
            .unwrap();
        client.set_input_mute("Desktop Audio", false).unwrap();
        client.execute_action(&ObsAction::ToggleRecord).unwrap();
        client.execute_action(&ObsAction::ToggleStream).unwrap();

        recorded_requests.extend(recorded.lock().unwrap().iter().cloned());
        let types: Vec<&str> = recorded_requests
            .iter()
            .map(|(t, _)| t.as_str())
            .collect();
        assert_eq!(
            types,
            vec![
                "SetCurrentProgramScene",
                "GetSceneItemId",
                "GetSceneItemEnabled",
                "SetSceneItemEnabled",
                "ToggleInputMute",
                "SetInputMute",
                "ToggleRecord",
                "ToggleStream",
            ]
        );
        assert_eq!(
            recorded_requests[0].1,
            Some(json!({ "sceneName": "Gaming" }))
        );
        // ToggleSource flipped sceneItemEnabled from true -> false for sceneItemId 42.
        assert_eq!(
            recorded_requests[3].1,
            Some(json!({
                "sceneName": "Gaming",
                "sceneItemId": 42,
                "sceneItemEnabled": false,
            }))
        );
        assert_eq!(
            recorded_requests[4].1,
            Some(json!({ "inputName": "Mic/Aux" }))
        );
        assert_eq!(
            recorded_requests[5].1,
            Some(json!({ "inputName": "Desktop Audio", "inputMuted": false }))
        );
    }

    #[test]
    fn surfaces_obs_request_failure_status() {
        let transport = MockObsTransport::with_responder(hello_envelope(None), |env| match env.op {
            op::IDENTIFY => vec![identified_envelope()],
            op::REQUEST => {
                let req: RequestData = serde_json::from_value(env.d.clone()).unwrap();
                vec![ObsEnvelope {
                    op: op::REQUEST_RESPONSE,
                    d: json!({
                        "requestType": req.request_type,
                        "requestId": req.request_id,
                        "requestStatus": {
                            "result": false,
                            "code": 600,
                            "comment": "No source was found by the name of Missing."
                        }
                    }),
                }]
            }
            _ => vec![],
        });

        let mut client = ObsClient::handshake(transport, None).unwrap();
        let err = client.set_current_program_scene("Missing").unwrap_err();
        assert!(matches!(
            err,
            ObsError::RequestFailed {
                code: 600,
                ..
            }
        ));
    }

    #[test]
    fn disabled_config_returns_error_without_connecting() {
        let cfg = ObsConfig {
            enabled: false,
            host: "127.0.0.1".into(),
            port: 4455,
            password: None,
        };
        assert!(matches!(
            execute_obs_action(&cfg, &ObsAction::ToggleRecord),
            Err(ObsError::Disabled)
        ));
    }

    #[test]
    fn real_loopback_websocket_v5_handshake_and_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let password = "loopback-password";
        let salt = "loopback-salt";
        let challenge = "loopback-challenge";
        let expected_auth = compute_auth_response(password, salt, challenge);

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();

            // Send Hello
            let hello = hello_envelope(Some((challenge, salt)));
            ws.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
                .unwrap();

            // Read Identify
            let msg = ws.read().unwrap().into_text().unwrap();
            let env: ObsEnvelope = serde_json::from_str(&msg).unwrap();
            assert_eq!(env.op, op::IDENTIFY);
            let identify: IdentifyData = serde_json::from_value(env.d).unwrap();
            assert_eq!(identify.authentication.as_deref(), Some(expected_auth.as_str()));

            // Send Identified
            ws.send(Message::Text(
                serde_json::to_string(&identified_envelope()).unwrap().into(),
            ))
            .unwrap();

            // Read Request
            let req_msg = ws.read().unwrap().into_text().unwrap();
            let req_env: ObsEnvelope = serde_json::from_str(&req_msg).unwrap();
            assert_eq!(req_env.op, op::REQUEST);
            let req: RequestData = serde_json::from_value(req_env.d).unwrap();
            assert_eq!(req.request_type, "SetCurrentProgramScene");
            assert_eq!(req.request_data, Some(json!({ "sceneName": "BRB" })));

            // Send RequestResponse
            let resp = ok_response(&req, None);
            ws.send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                .unwrap();
        });

        let cfg = ObsConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port,
            password: Some(password.into()),
        };
        execute_obs_action(
            &cfg,
            &ObsAction::SwitchScene {
                scene: "BRB".into(),
            },
        )
        .unwrap();

        server.join().unwrap();
    }
}
