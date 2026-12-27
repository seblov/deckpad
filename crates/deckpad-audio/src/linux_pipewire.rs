//! Real Linux PipeWire virtual microphone backend (`DeckPad Mic`).
//!
//! Creates a PipeWire `Audio/Source/Virtual` adapter node (`deckpad_mic` / `DeckPad Mic`),
//! manages PCM injection and physical microphone capture streams via `pipewire::stream::Stream`,
//! discovers live PipeWire graph nodes/ports via `Registry`, links ports via `link-factory`,
//! and tears down all links, streams, and virtual nodes cleanly on `stop()` / `Drop`.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use pipewire as pw;
use pw::context::Context;
use pw::link::Link;
use pw::main_loop::MainLoop;
use pw::node::Node;
use pw::properties::Properties;
use pw::proxy::ProxyT;
use pw::spa;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pw::spa::pod::Pod;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::utils::Direction;
use pw::stream::{Stream, StreamFlags, StreamState as PwStreamState};
use pw::types::ObjectType;

use crate::backend::{AudioBackend, AudioDeviceInfo, AudioError};
use crate::pipewire_graph::{
    AudioFormatSpec, ChannelPosition, DECKPAD_CAPTURE_STREAM_NAME, DECKPAD_INJECT_STREAM_NAME,
    GraphLink, GraphNode, GraphPort, PIPEWIRE_ADAPTER_FACTORY, PIPEWIRE_LINK_FACTORY,
    PcmRingBuffer, PipeWireNodeConfig, PipeWireNodeProperties, PipeWireSampleFormat,
    PipeWireSession, PortDirection, SessionState, StreamState, VirtualMicBridge,
};
use crate::playback::PlaybackEngine;

/// Commands sent from the public `PipeWireBackend` handle to the dedicated PipeWire MainLoop thread.
enum PwCommand {
    RefreshLinks,
    SelectPhysicalMic(Option<String>),
    Shutdown,
}

/// Runtime state held while the PipeWire worker thread is active.
struct ActiveRuntime {
    tx: pw::channel::Sender<PwCommand>,
    worker: Option<JoinHandle<()>>,
}

/// Real Linux PipeWire virtual microphone (`DeckPad Mic`) backend.
pub struct PipeWireBackend {
    config: PipeWireNodeConfig,
    session: Arc<Mutex<PipeWireSession>>,
    bridge: Arc<VirtualMicBridge>,
    runtime: Option<ActiveRuntime>,
}

impl Default for PipeWireBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl PipeWireBackend {
    /// Create a new PipeWire virtual microphone backend with default `DeckPad Mic` settings.
    pub fn new() -> Self {
        Self::with_config(PipeWireNodeConfig::default())
    }

    /// Create a new PipeWire virtual microphone backend with custom node/stream settings.
    pub fn with_config(config: PipeWireNodeConfig) -> Self {
        let normalized = config.normalized();
        let format = normalized.desired_format();
        let ring_frames = normalized.ring_buffer_frames;
        let session = PipeWireSession::new(normalized.clone());
        Self {
            config: normalized,
            session: Arc::new(Mutex::new(session)),
            bridge: Arc::new(VirtualMicBridge::new(format, ring_frames)),
            runtime: None,
        }
    }

    /// Attach a `PlaybackEngine` whose mic-routed audio will be injected into `DeckPad Mic`.
    pub fn attach_playback_engine(&self, engine: Arc<Mutex<PlaybackEngine>>) {
        self.bridge.attach_engine(engine);
    }

    /// Detach any attached `PlaybackEngine` (the virtual mic falls back to passthrough/silence).
    pub fn detach_playback_engine(&self) {
        self.bridge.detach_engine();
    }

    /// Access the lock-free PCM injection ring buffer feeding the PipeWire virtual mic stream.
    pub fn inject_ring(&self) -> Arc<PcmRingBuffer> {
        self.bridge.inject_ring()
    }

    /// Access the lock-free PCM capture ring buffer receiving frames from the physical mic.
    pub fn capture_ring(&self) -> Arc<PcmRingBuffer> {
        self.bridge.capture_ring()
    }

    /// Access the shared `VirtualMicBridge` for pumping `PlaybackEngine` blocks.
    pub fn bridge(&self) -> Arc<VirtualMicBridge> {
        Arc::clone(&self.bridge)
    }

    /// Select (or clear) the preferred physical microphone node by PipeWire name or description.
    pub fn select_physical_mic(&self, mic_name: Option<String>) -> Result<(), AudioError> {
        {
            let mut session = self
                .session
                .lock()
                .map_err(|_| AudioError::Backend("PipeWire session lock poisoned".into()))?;
            session.set_selected_physical_mic(mic_name.clone());
        }
        if let Some(runtime) = &self.runtime {
            let _ = runtime.tx.send(PwCommand::SelectPhysicalMic(mic_name));
        }
        Ok(())
    }

    /// Request a routing/link reconciliation on the active PipeWire thread.
    pub fn refresh_links(&self) {
        if let Some(runtime) = &self.runtime {
            let _ = runtime.tx.send(PwCommand::RefreshLinks);
        }
    }

    /// Snapshot of the current PipeWire session lifecycle state.
    pub fn session_state(&self) -> SessionState {
        self.session
            .lock()
            .map(|s| s.state().clone())
            .unwrap_or_else(|_| SessionState::Error("session lock poisoned".into()))
    }

    pub fn is_running(&self) -> bool {
        self.runtime.is_some() && self.session_state() == SessionState::Running
    }
}

impl Drop for PipeWireBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl AudioBackend for PipeWireBackend {
    fn name(&self) -> &'static str {
        "linux-pipewire"
    }

    fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        let session = self
            .session
            .lock()
            .map_err(|_| AudioError::Backend("PipeWire session lock poisoned".into()))?;
        Ok(session.graph().to_audio_devices())
    }

    fn start(&mut self) -> Result<(), AudioError> {
        if self.runtime.is_some() {
            return Ok(());
        }

        {
            let mut session = self
                .session
                .lock()
                .map_err(|_| AudioError::Backend("PipeWire session lock poisoned".into()))?;
            session.begin_start()?;
        }

        let (pw_tx, pw_rx) = pw::channel::channel::<PwCommand>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), AudioError>>();

        let config = self.config.clone();
        let session = Arc::clone(&self.session);
        let bridge = Arc::clone(&self.bridge);

        let worker = thread::Builder::new()
            .name("deckpad-pipewire".into())
            .spawn(move || {
                run_pipewire_loop(config, session, bridge, pw_rx, ready_tx);
            })
            .map_err(|err| {
                if let Ok(mut guard) = self.session.lock() {
                    guard.on_error(format!("failed to spawn PipeWire thread: {err}"));
                }
                AudioError::Backend(format!("failed to spawn PipeWire thread: {err}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                self.runtime = Some(ActiveRuntime {
                    tx: pw_tx,
                    worker: Some(worker),
                });
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err(AudioError::Backend(
                    "PipeWire worker exited before completing initialization".into(),
                ))
            }
        }
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        let Some(mut runtime) = self.runtime.take() else {
            return Ok(());
        };

        let _ = runtime.tx.send(PwCommand::Shutdown);
        if let Some(handle) = runtime.worker.take() {
            let _ = handle.join();
        }
        self.bridge.clear_buffers();
        Ok(())
    }
}

fn to_pw_properties(props: &PipeWireNodeProperties) -> Properties {
    let mut pw_props = Properties::new();
    for (key, value) in props.iter() {
        pw_props.insert(key, value);
    }
    pw_props
}

fn to_spa_audio_format(format: PipeWireSampleFormat) -> AudioFormat {
    match format {
        PipeWireSampleFormat::F32Le => AudioFormat::F32LE,
        PipeWireSampleFormat::S32Le => AudioFormat::S32LE,
        PipeWireSampleFormat::S24Le => AudioFormat::S24LE,
        PipeWireSampleFormat::S16Le => AudioFormat::S16LE,
    }
}

fn map_pw_stream_state(state: PwStreamState) -> StreamState {
    match state {
        PwStreamState::Unconnected => StreamState::Unconnected,
        PwStreamState::Connecting => StreamState::Connecting,
        PwStreamState::Paused => StreamState::Paused,
        PwStreamState::Streaming => StreamState::Streaming,
        PwStreamState::Error(msg) => StreamState::Error(msg),
    }
}

fn serialize_audio_format_pod(spec: AudioFormatSpec) -> Result<Vec<u8>, AudioError> {
    let mut audio_info = AudioInfoRaw::new();
    audio_info.set_format(to_spa_audio_format(spec.format));
    audio_info.set_rate(spec.sample_rate);
    audio_info.set_channels(u32::from(spec.channels));

    let mut position = [0u32; spa::param::audio::MAX_CHANNELS];
    for (idx, ch_pos) in ChannelPosition::default_for_channels(spec.channels)
        .iter()
        .take(spa::param::audio::MAX_CHANNELS)
        .enumerate()
    {
        position[idx] = match ch_pos {
            ChannelPosition::Mono => spa::sys::SPA_AUDIO_CHANNEL_MONO,
            ChannelPosition::Fl => spa::sys::SPA_AUDIO_CHANNEL_FL,
            ChannelPosition::Fr => spa::sys::SPA_AUDIO_CHANNEL_FR,
            ChannelPosition::Fc => spa::sys::SPA_AUDIO_CHANNEL_FC,
            ChannelPosition::Lfe => spa::sys::SPA_AUDIO_CHANNEL_LFE,
            ChannelPosition::Rl => spa::sys::SPA_AUDIO_CHANNEL_RL,
            ChannelPosition::Rr => spa::sys::SPA_AUDIO_CHANNEL_RR,
            ChannelPosition::Aux(n) => spa::sys::SPA_AUDIO_CHANNEL_START_Aux + u32::from(*n),
            ChannelPosition::Custom(_) => spa::sys::SPA_AUDIO_CHANNEL_UNKNOWN,
        };
    }
    audio_info.set_position(position);

    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: audio_info.into(),
    };
    let (bytes, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .map_err(|err| AudioError::Backend(format!("failed to serialize SPA audio pod: {err:?}")))?;
    Ok(bytes.into_inner())
}

fn reconcile_links(
    core: &pw::core::Core,
    registry: &pw::registry::Registry,
    session: &Arc<Mutex<PipeWireSession>>,
    active_links: &mut HashMap<u32, Link>,
) {
    let plan = {
        let Ok(guard) = session.lock() else {
            return;
        };
        match guard.plan_routing() {
            Ok(plan) => plan,
            Err(_) => return,
        }
    };

    for link_id in &plan.to_destroy {
        active_links.remove(link_id);
        registry.destroy_global(*link_id);
    }

    let mut managed_ids = plan.unchanged;
    for desired in &plan.to_create {
        let props = to_pw_properties(&PipeWireNodeProperties::for_link(desired));
        if let Ok(link) = core.create_object::<Link>(PIPEWIRE_LINK_FACTORY, &props) {
            let id = link.upcast_ref().id();
            active_links.insert(id, link);
            managed_ids.push(id);
        }
    }

    if let Ok(mut guard) = session.lock() {
        guard.record_managed_links(managed_ids);
    }
}

fn run_pipewire_loop(
    config: PipeWireNodeConfig,
    session: Arc<Mutex<PipeWireSession>>,
    bridge: Arc<VirtualMicBridge>,
    pw_rx: pw::channel::Receiver<PwCommand>,
    ready_tx: mpsc::Sender<Result<(), AudioError>>,
) {
    pw::init();

    let mainloop = match MainLoop::new(None) {
        Ok(ml) => ml,
        Err(err) => {
            let err = AudioError::Backend(format!("PipeWire MainLoop::new failed: {err}"));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let context = match Context::new(&mainloop) {
        Ok(ctx) => ctx,
        Err(err) => {
            let err = AudioError::Backend(format!("PipeWire Context::new failed: {err}"));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let core = match context.connect(None) {
        Ok(core) => core,
        Err(err) => {
            let err = AudioError::Backend(format!("PipeWire Core connect failed: {err}"));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    if let Ok(mut s) = session.lock() {
        let _ = s.on_connected();
    }

    let registry = match core.get_registry() {
        Ok(reg) => reg,
        Err(err) => {
            let err = AudioError::Backend(format!("PipeWire get_registry failed: {err}"));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    // 1. Create the virtual microphone source node (`DeckPad Mic`, `Audio/Source/Virtual`).
    let virtual_props = to_pw_properties(&PipeWireNodeProperties::for_virtual_mic_node(&config));
    let virtual_node: Option<Node> = match core.create_object::<Node>(PIPEWIRE_ADAPTER_FACTORY, &virtual_props) {
        Ok(node) => {
            let id = node.upcast_ref().id();
            if let Ok(mut s) = session.lock() {
                let _ = s.on_virtual_node_ready(id);
            }
            Some(node)
        }
        Err(err) => {
            let err = AudioError::Backend(format!(
                "failed to create PipeWire virtual mic node '{}': {err}",
                config.node_name
            ));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    // 2. Register PipeWire graph discovery listener (nodes, ports, links).
    let session_reg_add = Arc::clone(&session);
    let session_reg_rem = Arc::clone(&session);
    let virtual_name = config.node_name.clone();
    let _registry_listener = registry
        .add_listener_local()
        .global(move |global| {
            let Some(props) = global.props else {
                return;
            };
            let Ok(mut guard) = session_reg_add.lock() else {
                return;
            };
            match global.type_ {
                ObjectType::Node => {
                    let name = props.get("node.name").unwrap_or_default().to_string();
                    let description = props
                        .get("node.description")
                        .or_else(|| props.get("node.nick"))
                        .unwrap_or(&name)
                        .to_string();
                    let media_class = props.get("media.class").unwrap_or_default().to_string();
                    let sample_rate = props
                        .get("audio.rate")
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(config.sample_rate);
                    let channels = props
                        .get("audio.channels")
                        .and_then(|v| v.parse::<u16>().ok())
                        .unwrap_or(config.channels);
                    let is_default = props.get("priority.session").is_some();

                    if name == virtual_name && guard.virtual_node_id().is_none() {
                        let _ = guard.on_virtual_node_ready(global.id);
                    } else if name == DECKPAD_INJECT_STREAM_NAME {
                        guard.set_inject_node_id(Some(global.id));
                    } else if name == DECKPAD_CAPTURE_STREAM_NAME {
                        guard.set_capture_node_id(Some(global.id));
                    }

                    guard.graph_mut().upsert_node(GraphNode {
                        id: global.id,
                        name,
                        description,
                        media_class,
                        sample_rate,
                        channels,
                        is_default,
                    });
                }
                ObjectType::Port => {
                    let Some(node_id) = props.get("node.id").and_then(|v| v.parse::<u32>().ok()) else {
                        return;
                    };
                    let direction = match props.get("port.direction") {
                        Some("in") => PortDirection::Input,
                        Some("out") => PortDirection::Output,
                        _ => return,
                    };
                    let name = props.get("port.name").unwrap_or_default().to_string();
                    let channel_index = props
                        .get("port.id")
                        .and_then(|v| v.parse::<u16>().ok())
                        .unwrap_or(0);
                    let channel_position = props
                        .get("audio.channel")
                        .map(ChannelPosition::from_pw_str)
                        .unwrap_or_else(|| ChannelPosition::Aux(channel_index));

                    guard.graph_mut().upsert_port(GraphPort {
                        id: global.id,
                        node_id,
                        name,
                        direction,
                        channel_index,
                        channel_position,
                    });
                }
                ObjectType::Link => {
                    let (Some(out_node), Some(out_port), Some(in_node), Some(in_port)) = (
                        props.get("link.output.node").and_then(|v| v.parse::<u32>().ok()),
                        props.get("link.output.port").and_then(|v| v.parse::<u32>().ok()),
                        props.get("link.input.node").and_then(|v| v.parse::<u32>().ok()),
                        props.get("link.input.port").and_then(|v| v.parse::<u32>().ok()),
                    ) else {
                        return;
                    };
                    guard.graph_mut().upsert_link(GraphLink {
                        id: global.id,
                        output_node_id: out_node,
                        output_port_id: out_port,
                        input_node_id: in_node,
                        input_port_id: in_port,
                    });
                }
                _ => {}
            }
        })
        .global_remove(move |id| {
            if let Ok(mut guard) = session_reg_rem.lock() {
                guard.graph_mut().remove_global(id);
            }
        })
        .register();

    // 3. Create PCM injection stream (`Direction::Output`) feeding `DeckPad Mic`.
    let format_spec = bridge.format();
    let format_pod_bytes = match serialize_audio_format_pod(format_spec) {
        Ok(bytes) => bytes,
        Err(err) => {
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let inject_props = to_pw_properties(&PipeWireNodeProperties::for_inject_stream(&config));
    let inject_stream = match Stream::new(&core, DECKPAD_INJECT_STREAM_NAME, inject_props) {
        Ok(stream) => stream,
        Err(err) => {
            let err = AudioError::Backend(format!("failed to create PipeWire inject stream: {err}"));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let stride = format_spec.frame_stride_bytes() as i32;
    let inject_bridge = Arc::clone(&bridge);
    let inject_session = Arc::clone(&session);
    let _inject_listener = match inject_stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_, _, _, new_state| {
            if let Ok(mut s) = inject_session.lock() {
                s.on_inject_stream_state(map_pw_stream_state(new_state));
            }
        })
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let written_bytes = if let Some(slice) = data.data() {
                inject_bridge.fill_pipewire_output_buffer(slice)
            } else {
                0
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = stride;
            *chunk.size_mut() = written_bytes as u32;
        })
        .register()
    {
        Ok(listener) => listener,
        Err(err) => {
            let err = AudioError::Backend(format!("failed to register inject stream listener: {err}"));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    if let Some(pod) = Pod::from_bytes(&format_pod_bytes) {
        let mut params = [pod];
        if let Err(err) = inject_stream.connect(
            Direction::Output,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut params,
        ) {
            let err = AudioError::Backend(format!("failed to connect PipeWire inject stream: {err}"));
            if let Ok(mut s) = session.lock() {
                s.on_error(err.to_string());
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    }

    // 4. Create physical mic capture stream (`Direction::Input`) feeding `capture_ring`.
    let selected_mic = session
        .lock()
        .ok()
        .and_then(|s| s.selected_physical_mic().map(str::to_string));
    let capture_props = to_pw_properties(&PipeWireNodeProperties::for_capture_stream(
        &config,
        selected_mic.as_deref(),
    ));
    let capture_stream = Stream::new(&core, DECKPAD_CAPTURE_STREAM_NAME, capture_props).ok();
    let _capture_listener = capture_stream.as_ref().and_then(|stream| {
        let cap_bridge = Arc::clone(&bridge);
        let cap_session = Arc::clone(&session);
        let listener = stream
            .add_local_listener_with_user_data(())
            .state_changed(move |_, _, _, new_state| {
                if let Ok(mut s) = cap_session.lock() {
                    s.on_capture_stream_state(map_pw_stream_state(new_state));
                }
            })
            .process(move |stream, _| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let datas = buffer.datas_mut();
                if datas.is_empty() {
                    return;
                }
                let data = &mut datas[0];
                let chunk_size = data.chunk().size() as usize;
                let chunk_offset = data.chunk().offset() as usize;
                if let Some(slice) = data.data() {
                    let end = chunk_offset.saturating_add(chunk_size).min(slice.len());
                    if chunk_offset < end {
                        cap_bridge.ingest_pipewire_capture_buffer(&slice[chunk_offset..end]);
                    }
                }
            })
            .register()
            .ok()?;

        if let Some(pod) = Pod::from_bytes(&format_pod_bytes) {
            let mut params = [pod];
            let _ = stream.connect(
                Direction::Input,
                None,
                StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
                &mut params,
            );
        }
        Some(listener)
    });

    // 5. Signal readiness and handle commands until Shutdown.
    let _ = ready_tx.send(Ok(()));

    let active_links: Arc<Mutex<HashMap<u32, Link>>> = Arc::new(Mutex::new(HashMap::new()));
    let loop_weak = mainloop.downgrade();
    let session_cmd = Arc::clone(&session);
    let links_cmd = Arc::clone(&active_links);

    let _receiver = pw_rx.attach(mainloop.loop_(), move |cmd| match cmd {
        PwCommand::RefreshLinks => {
            if let Ok(mut links) = links_cmd.lock() {
                reconcile_links(&core, &registry, &session_cmd, &mut links);
            }
        }
        PwCommand::SelectPhysicalMic(mic) => {
            if let Ok(mut guard) = session_cmd.lock() {
                guard.set_selected_physical_mic(mic);
            }
            if let Ok(mut links) = links_cmd.lock() {
                reconcile_links(&core, &registry, &session_cmd, &mut links);
            }
        }
        PwCommand::Shutdown => {
            let teardown = session_cmd
                .lock()
                .map(|mut s| s.begin_stop())
                .unwrap_or_default();
            if let Ok(mut links) = links_cmd.lock() {
                for link_id in &teardown.destroy_link_ids {
                    links.remove(link_id);
                    registry.destroy_global(*link_id);
                }
                links.clear();
            }
            if teardown.disconnect_inject_stream {
                let _ = inject_stream.disconnect();
            }
            if teardown.disconnect_capture_stream
                && let Some(ref stream) = capture_stream
            {
                let _ = stream.disconnect();
            }
            if let Some(ml) = loop_weak.upgrade() {
                ml.quit();
            }
        }
    });

    mainloop.run();

    // 6. Clean teardown: drop links, streams, and virtual node proxy, then finalize session state.
    if let Ok(mut links) = active_links.lock() {
        links.clear();
    }
    drop(virtual_node);
    if let Ok(mut guard) = session.lock() {
        guard.finish_stop();
    }
}
