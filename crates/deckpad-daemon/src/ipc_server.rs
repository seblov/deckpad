//! Native DeckPad IPC: command dispatcher, framed connection handler, and OS listeners.
//!
//! Native IPC uses length-prefixed JSON frames from [`deckpad_core::ipc`] over
//! `\\.\pipe\deckpad_ipc` on Windows or a Unix domain socket elsewhere.

use crate::remote_control;
use crate::state::{DaemonState, RecordingSource};
use deckpad_audio::{AudioBackend, CpalBackend, DeviceKind, RecordingFormat};
use deckpad_core::ipc::{
    DaemonCommand, DaemonResponse, IpcAudioDevice, IpcError, IpcRecordingFormat,
    IpcRecordingSource, read_frame, write_frame,
};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Apply one framed native IPC command to daemon state.
pub fn dispatch_ipc(state: &mut DaemonState, command: DaemonCommand) -> DaemonResponse {
    match command {
        DaemonCommand::Ping => DaemonResponse::Pong,
        DaemonCommand::GetStatus => DaemonResponse::Status(state.status()),
        DaemonCommand::PlaySound { sound_id, routing } => {
            match state.sounds.iter().position(|sound| sound.id == sound_id) {
                Some(position) => {
                    state.start_playback_at(position, routing);
                    DaemonResponse::Ok
                }
                None => DaemonResponse::Error(format!("sound not found: {}", sound_id.0)),
            }
        }
        DaemonCommand::PlayIndex { index, routing } => {
            if index == 0 || index as usize > state.sounds.len() {
                DaemonResponse::Error(format!("sound index out of range: {index}"))
            } else {
                state.start_playback_at(index as usize - 1, routing);
                DaemonResponse::Ok
            }
        }
        DaemonCommand::StopAll => {
            state.stop_playback();
            DaemonResponse::Ok
        }
        DaemonCommand::TogglePause => {
            state.toggle_pause();
            DaemonResponse::Ok
        }
        DaemonCommand::SetMasterVolumeDb(db) => {
            state.set_master_volume_db(db);
            DaemonResponse::Ok
        }
        DaemonCommand::SetMicMuted(muted) => {
            state.set_mic_muted(muted);
            DaemonResponse::Ok
        }
        DaemonCommand::TriggerDeckKey { deck_id, key_index } => {
            match state.trigger_deck_key(&deck_id, key_index) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::ListAudioDevices => list_audio_devices(state),
        DaemonCommand::SetAudioDevices {
            input_device,
            output_device,
            mic_output_device,
        } => match set_audio_devices(state, input_device, output_device, mic_output_device) {
            Ok(()) => DaemonResponse::Ok,
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::GetConfig => DaemonResponse::Config(state.config.clone()),
        DaemonCommand::UpdateConfig(config) => {
            state.apply_config(config);
            state.save_config();
            DaemonResponse::Ok
        }
        DaemonCommand::SyncLibrary { library } => {
            state.sync_library(library);
            DaemonResponse::Ok
        }
        DaemonCommand::ListPhysicalDecks => {
            let (decks, elgato_software_running) = state.list_physical_decks();
            DaemonResponse::PhysicalDecks {
                decks,
                elgato_software_running,
            }
        }
        DaemonCommand::RefreshPhysicalDecks => match state.refresh_physical_decks() {
            Ok(connected) => {
                if !connected.is_empty() {
                    info!(decks = ?connected, "connected physical Stream Decks");
                }
                let (decks, elgato_software_running) = state.list_physical_decks();
                DaemonResponse::PhysicalDecks {
                    decks,
                    elgato_software_running,
                }
            }
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::SetDeckBrightness { deck_id, percent } => {
            match state.set_deck_brightness(&deck_id, percent) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::BindAndUploadDeckKey {
            deck_id,
            key_index,
            label,
            color_hex,
            sound_index,
        } => match state.bind_and_upload_deck_key(
            &deck_id,
            key_index,
            &label,
            &color_hex,
            sound_index,
        ) {
            Ok(()) => DaemonResponse::Ok,
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::PushDeckToHardware { deck_id } => {
            match state.push_deck_to_hardware(&deck_id) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::ResetPhysicalDeck { deck_id } => {
            match state.reset_physical_deck(&deck_id) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::SyncDeckProfile { deck_id, profile } => {
            match state.sync_deck_profile(&deck_id, profile) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::GetDeckProfile { deck_id } => {
            let (profile, active_page) = state.get_deck_profile(&deck_id);
            DaemonResponse::DeckProfile {
                profile,
                active_page,
            }
        }
        DaemonCommand::SetDeckPage {
            deck_id,
            page_index,
        } => match state.set_deck_page(&deck_id, page_index) {
            Ok(()) => DaemonResponse::Ok,
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::BindDeckKey {
            deck_id,
            page_index,
            key_index,
            key,
        } => match state.bind_deck_key(&deck_id, page_index, key_index, key) {
            Ok(()) => DaemonResponse::Ok,
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::ClearDeckKey {
            deck_id,
            page_index,
            key_index,
        } => match state.clear_deck_key(&deck_id, page_index, key_index) {
            Ok(()) => DaemonResponse::Ok,
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::StartRecording { source, format } => {
            let source = match source {
                IpcRecordingSource::Microphone => RecordingSource::Microphone,
                IpcRecordingSource::Speakers => RecordingSource::Speakers,
                IpcRecordingSource::Both => RecordingSource::Both,
            };
            let format = format.map(|fmt| match fmt {
                IpcRecordingFormat::Wav => RecordingFormat::Wav,
                IpcRecordingFormat::Flac => RecordingFormat::Flac,
            });
            match state.start_recording(source, format) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err.to_string()),
            }
        }
        DaemonCommand::StopRecording {
            output_path,
            format,
            import_to_library,
            title,
        } => {
            let format = format.map(|fmt| match fmt {
                IpcRecordingFormat::Wav => RecordingFormat::Wav,
                IpcRecordingFormat::Flac => RecordingFormat::Flac,
            });
            match state.stop_recording(output_path, format, import_to_library, title) {
                Ok(outcome) => DaemonResponse::RecordingStopped {
                    path: outcome.saved_path,
                    duration_ms: outcome.clip.duration_ms,
                    sound_id: outcome.sound_id,
                },
                Err(err) => DaemonResponse::Error(err.to_string()),
            }
        }
        DaemonCommand::GetRecordingStatus => {
            DaemonResponse::RecordingStatus(state.recording_status())
        }
        DaemonCommand::ListPlugins => {
            DaemonResponse::Plugins(state.plugin_runtime.list_plugins())
        }
        DaemonCommand::RescanPlugins => match state.plugin_runtime.rescan_plugins() {
            Ok(plugins) => DaemonResponse::Plugins(plugins),
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::InstallPlugin { source_path } => {
            match state.plugin_runtime.install_plugin(&source_path) {
                Ok(info) => DaemonResponse::PluginInstalled(info),
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::StartPlugin { plugin_id } => {
            match state.plugin_runtime.start_plugin(&plugin_id) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::StopPlugin { plugin_id } => {
            match state.plugin_runtime.stop_plugin(&plugin_id) {
                Ok(()) => DaemonResponse::Ok,
                Err(err) => DaemonResponse::Error(err),
            }
        }
        DaemonCommand::TriggerPluginAction {
            action_uuid,
            context,
            settings,
            is_key_up,
        } => match state
            .plugin_runtime
            .trigger_action(&action_uuid, &context, settings, is_key_up)
        {
            Ok(()) => DaemonResponse::Ok,
            Err(err) => DaemonResponse::Error(err),
        },
        DaemonCommand::GetPluginKeyStates => {
            DaemonResponse::PluginKeyStates(state.plugin_runtime.key_states())
        }
    }
}

fn list_audio_devices(state: &DaemonState) -> DaemonResponse {
    let backend = CpalBackend::new();
    let devices = match backend.list_devices() {
        Ok(devices) => devices,
        Err(err) => return DaemonResponse::Error(err.to_string()),
    };
    let mut default_input_seen = false;
    let mut default_output_seen = false;
    // shortcut: the CPAL backend has no OS default-device query; mark the configured device,
    // or the first device of each direction when none is configured.
    let devices = devices
        .into_iter()
        .map(|device| {
            let (is_input, is_output) = match device.kind {
                DeviceKind::Input | DeviceKind::VirtualMic => (true, false),
                DeviceKind::Output => (false, true),
            };
            let configured = if is_input {
                state.config.audio.input_device.as_deref()
            } else {
                state.config.audio.output_device.as_deref()
            };
            let is_default = match configured {
                Some(selected) => selected == device.name || selected == device.id,
                None if is_input => !std::mem::replace(&mut default_input_seen, true),
                None => !std::mem::replace(&mut default_output_seen, true),
            };
            IpcAudioDevice {
                id: device.id,
                name: device.name,
                is_input,
                is_output,
                is_default,
            }
        })
        .collect();
    DaemonResponse::AudioDevices(devices)
}

fn set_audio_devices(
    state: &mut DaemonState,
    input_device: Option<String>,
    output_device: Option<String>,
    mic_output_device: Option<String>,
) -> Result<(), String> {
    let Some(backend) = state.cpal_backend.clone() else {
        state.config.audio.input_device = input_device;
        state.config.audio.output_device = output_device;
        state.config.audio.mic_output_device = mic_output_device;
        state.save_config();
        return Ok(());
    };
    let input_changed = state.config.audio.input_device != input_device;
    let mic_output_changed = state.config.audio.mic_output_device != mic_output_device;
    let mic_out_trimmed = mic_output_device
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let should_reprobe_mic = input_changed
        || mic_output_changed
        || (mic_out_trimmed.is_none() && !state.mic_injection_mode().is_apo());
    let candidate_sink: Option<Arc<dyn deckpad_audio::MicInjectionSink>> = if should_reprobe_mic {
        let (sample_rate, channels) = {
            let engine = state
                .playback_engine
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let cfg = engine.config();
            (cfg.sample_rate.max(1), cfg.channels.max(1))
        };
        if let Some(mic_out) = mic_out_trimmed {
            match deckpad_audio::CpalVirtualOutputSink::open(mic_out, sample_rate, channels) {
                Ok(sink) => Some(Arc::new(sink)),
                Err(err) => {
                    let message = format!(
                        "failed to open mic / virtual output device '{mic_out}': {err}"
                    );
                    state.audio_error = Some(message.clone());
                    return Err(message);
                }
            }
        } else {
            match deckpad_audio::create_windows_apo_sink_or_fallback(
                input_device.as_deref(),
                sample_rate,
                channels,
                state.config.audio.windows_allow_virtual_fallback,
            ) {
                Ok(sink) => Some(sink),
                Err(err) => {
                    warn!(
                        input_device = ?input_device,
                        error = %err,
                        "failed to build microphone injection sink for new input device"
                    );
                    None
                }
            }
        }
    } else {
        None
    };

    let engine = Arc::clone(&state.playback_engine);
    let stream_device = output_device.clone();
    let (result, stream_active, installed_sink) = {
        let mut backend = backend.lock().unwrap_or_else(|poison| poison.into_inner());
        let prev_sink = backend.mic_sink().cloned();
        if let Some(sink) = candidate_sink.as_ref() {
            backend.set_mic_sink(Some(Arc::clone(sink)));
        }
        let result = backend.start_playback_stream_for_device(engine, stream_device.as_deref());
        let installed = if result.is_ok() {
            candidate_sink
        } else {
            if candidate_sink.is_some() {
                backend.set_mic_sink(prev_sink);
            }
            None
        };
        (result, backend.is_playback_stream_active(), installed)
    };
    match result {
        Ok(()) => {
            state.config.audio.input_device = input_device;
            state.config.audio.output_device = output_device;
            state.config.audio.mic_output_device = mic_output_device;
            if let Some(sink) = installed_sink {
                state.mic_sink = Some(sink);
            }
            state.save_config();
            state.record_audio_stream_result(Ok(()));
            info!(output_device = ?stream_device, "switched speaker playback stream");
            Ok(())
        }
        Err(err) => {
            let message = err.to_string();
            state.record_audio_stream_failure(message.clone(), stream_active);
            warn!(
                output_device = ?stream_device,
                error = %message,
                "failed to switch speaker playback stream"
            );
            Err(message)
        }
    }
}

/// Process framed commands from one client stream until clean EOF.
///
/// Generic over `Read + Write` so it can be exercised with in-memory streams
/// without spawning a live OS pipe.
pub fn handle_ipc_connection<S: Read + Write>(
    state: &mut DaemonState,
    mut stream: S,
) -> Result<(), IpcError> {
    loop {
        match read_frame::<_, DaemonCommand>(&mut stream) {
            Ok(command) => {
                let response = dispatch_ipc(state, command);
                write_frame(&mut stream, &response)?;
            }
            Err(IpcError::Io(err)) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(err) => return Err(err),
        }
    }
}

/// Shared-state variant used by the OS listener: locks only while handling a frame.
pub fn handle_ipc_connection_shared<S: Read + Write>(
    state: &Mutex<DaemonState>,
    mut stream: S,
) -> Result<(), IpcError> {
    loop {
        match read_frame::<_, DaemonCommand>(&mut stream) {
            Ok(command) => {
                let response = {
                    let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
                    dispatch_ipc(&mut guard, command)
                };
                write_frame(&mut stream, &response)?;
            }
            Err(IpcError::Io(err)) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(err) => return Err(err),
        }
    }
}

/// Serve native DeckPad IPC connections on the configured endpoint (blocking).
pub fn serve_ipc(endpoint: &str, state: Arc<Mutex<DaemonState>>) -> io::Result<()> {
    #[cfg(windows)]
    {
        win_pipe::serve_pipe_loop(endpoint, false, 64 * 1024, move |stream| {
            let _ = handle_ipc_connection_shared(&state, stream);
        })
    }
    #[cfg(unix)]
    {
        unix_listener::serve_ipc_unix(endpoint, state)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (endpoint, state);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native IPC listeners are unsupported on this platform",
        ))
    }
}

/// Serve Soundpad Remote Control compatibility connections (blocking).
pub fn serve_remote_control(endpoint: &str, state: Arc<Mutex<DaemonState>>) -> io::Result<()> {
    #[cfg(windows)]
    {
        win_pipe::serve_pipe_loop(
            endpoint,
            true,
            remote_control::MAX_MESSAGE_SIZE as u32,
            move |stream| {
                let _ = remote_control::handle_remote_control_connection_shared(&state, stream);
            },
        )
    }
    #[cfg(unix)]
    {
        unix_listener::serve_remote_control_unix(endpoint, state)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (endpoint, state);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "remote control listeners are unsupported on this platform",
        ))
    }
}

#[cfg(windows)]
mod win_pipe {
    //! Minimal blocking Win32 named-pipe server wrapper.

    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr;
    use std::sync::Arc;

    type Handle = *mut core::ffi::c_void;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_TYPE_MESSAGE: u32 = 0x0000_0004;
    const PIPE_READMODE_MESSAGE: u32 = 0x0000_0002;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const MAX_INSTANCES: u32 = 255;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const INVALID_HANDLE_VALUE: Handle = usize::MAX as Handle;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn InitializeSecurityDescriptor(
            p_security_descriptor: *mut core::ffi::c_void,
            dw_revision: u32,
        ) -> i32;
        fn SetSecurityDescriptorDacl(
            p_security_descriptor: *mut core::ffi::c_void,
            b_dacl_present: i32,
            p_dacl: *const core::ffi::c_void,
            b_dacl_defaulted: i32,
        ) -> i32;
    }

    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut core::ffi::c_void,
        b_inherit_handle: i32,
    }

    /// 64-byte buffer matching `SECURITY_DESCRIPTOR` (40 bytes on x64, 20 on x86).
    #[repr(C, align(8))]
    struct RawSecurityDescriptor([u8; 64]);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            lp_name: *const u16,
            dw_open_mode: u32,
            dw_pipe_mode: u32,
            n_max_instances: u32,
            n_out_buffer_size: u32,
            n_in_buffer_size: u32,
            n_default_time_out: u32,
            lp_security_attributes: *mut core::ffi::c_void,
        ) -> Handle;
        fn ConnectNamedPipe(h_pipe: Handle, lp_overlapped: *mut core::ffi::c_void) -> i32;
        fn DisconnectNamedPipe(h_pipe: Handle) -> i32;
        fn FlushFileBuffers(h_pipe: Handle) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
    }

    pub struct NamedPipeStream {
        file: File,
    }

    impl Read for NamedPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.file.read(buf)
        }
    }

    impl Write for NamedPipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.file.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    impl Drop for NamedPipeStream {
        fn drop(&mut self) {
            let handle = self.file.as_raw_handle();
            // Best-effort flush and disconnect before File closes the handle.
            unsafe {
                FlushFileBuffers(handle);
                DisconnectNamedPipe(handle);
            }
        }
    }

    /// Create one pipe instance and block until a client connects.
    fn connect_next(name: &str, message_mode: bool, buffer_size: u32) -> io::Result<NamedPipeStream> {
        let wide: Vec<u16> = OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let pipe_mode = if message_mode {
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT
        } else {
            PIPE_TYPE_BYTE | PIPE_WAIT
        };
        // Use a permissive NULL DACL so normal-user GUI/CLI/Remote-Control clients can
        // connect even if deckpad-daemon was started elevated (e.g. by an installer or service).
        let mut sd = RawSecurityDescriptor([0u8; 64]);
        let mut sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd.0.as_mut_ptr().cast(),
            b_inherit_handle: 0,
        };
        let sa_ptr = unsafe {
            let init_ok = InitializeSecurityDescriptor(
                sa.lp_security_descriptor,
                SECURITY_DESCRIPTOR_REVISION,
            ) != 0;
            let dacl_ok = init_ok
                && SetSecurityDescriptorDacl(sa.lp_security_descriptor, 1, ptr::null(), 0) != 0;
            if dacl_ok {
                (&mut sa as *mut SecurityAttributes).cast()
            } else {
                ptr::null_mut()
            }
        };

        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                pipe_mode,
                MAX_INSTANCES,
                buffer_size,
                buffer_size,
                0,
                sa_ptr,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let connected = unsafe { ConnectNamedPipe(handle, ptr::null_mut()) };
        if connected == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(err);
            }
        }
        let file = unsafe { File::from_raw_handle(handle) };
        Ok(NamedPipeStream { file })
    }

    pub fn serve_pipe_loop<F>(
        name: &str,
        message_mode: bool,
        buffer_size: u32,
        handler: F,
    ) -> io::Result<()>
    where
        F: Fn(NamedPipeStream) + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        loop {
            let stream = connect_next(name, message_mode, buffer_size)?;
            let handler = Arc::clone(&handler);
            std::thread::spawn(move || handler(stream));
        }
    }
}

#[cfg(unix)]
mod unix_listener {
    use super::*;
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixListener;

    fn bind_listener(endpoint: &str) -> io::Result<UnixListener> {
        let path = std::path::Path::new(endpoint);
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            if metadata.file_type().is_socket() {
                let _ = std::fs::remove_file(path);
            }
        }
        UnixListener::bind(path)
    }

    pub fn serve_ipc_unix(
        endpoint: &str,
        state: Arc<Mutex<DaemonState>>,
    ) -> io::Result<()> {
        let listener = bind_listener(endpoint)?;
        for stream in listener.incoming() {
            let stream = stream?;
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                let _ = handle_ipc_connection_shared(&state, stream);
            });
        }
        Ok(())
    }

    pub fn serve_remote_control_unix(
        endpoint: &str,
        state: Arc<Mutex<DaemonState>>,
    ) -> io::Result<()> {
        let listener = bind_listener(endpoint)?;
        for stream in listener.incoming() {
            let stream = stream?;
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                let _ =
                    remote_control::handle_remote_control_connection_shared(&state, stream);
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck_hw::poll_physical_decks_once;
    use crate::hotkeys::{HotkeyBinding, HotkeyTarget};
    use crate::state::PlayStatus;
    use deckpad_core::config::AppConfig;
    use deckpad_core::deck::{DeckAction, DeckDeviceKind, DeckKey, DeckPage, DeckProfile, KeyVisual};
    use deckpad_core::ipc::{DaemonStatus, decode_frame, encode_frame};
    use deckpad_core::library::{DeckStore, SoundLibrary};
    use deckpad_core::sound::{RoutingTarget, SoundEdit, SoundEntry, SoundId};
    use deckpad_streamdeck::MemoryTransport;
    use deckpad_streamdeck::manager::ConnectedDeck;
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::fs;
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    struct MemoryStream {
        incoming: std::io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl MemoryStream {
        fn new(incoming: Vec<u8>) -> Self {
            Self {
                incoming: std::io::Cursor::new(incoming),
                written: Vec::new(),
            }
        }
    }

    impl Read for MemoryStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.incoming.read(buf)
        }
    }

    impl Write for MemoryStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn state_with_sounds() -> DaemonState {
        let make = |index: u32, title: &str| SoundEntry {
            id: SoundId::new(),
            index,
            title: title.to_string(),
            path: PathBuf::from(format!(r"C:\Sounds\{title}.wav")),
            duration_ms: Some(90_000),
            hotkey: None,
            category_id: None,
            edit: SoundEdit::default(),
        };
        DaemonState::with_library(
            AppConfig::default(),
            vec![make(1, "One"), make(2, "Two")],
            Vec::new(),
        )
    }

    fn decode_all_responses(bytes: &[u8]) -> Vec<DaemonResponse> {
        let mut cursor = std::io::Cursor::new(bytes);
        let mut responses = Vec::new();
        while (cursor.position() as usize) < bytes.len() {
            responses.push(read_frame(&mut cursor).expect("decode response frame"));
        }
        responses
    }

    fn write_pcm16_wav(path: &Path, sample_rate: u32, channels: u16, frames: usize) {
        let data_len = (frames * usize::from(channels) * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for frame in 0..frames {
            let phase = frame as f32 / sample_rate as f32 * 440.0 * std::f32::consts::TAU;
            let sample = (phase.sin() * 0.5 * f32::from(i16::MAX)) as i16;
            for _ in 0..channels {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        fs::write(path, bytes).unwrap();
    }

    fn key_jpeg(reports: &[Vec<u8>], key_index: u8) -> Vec<u8> {
        let mut jpeg = Vec::new();
        for report in reports.iter().filter(|report| report[2] == key_index) {
            let len = u16::from_le_bytes(report[4..6].try_into().unwrap()) as usize;
            jpeg.extend_from_slice(&report[8..8 + len]);
        }
        jpeg
    }

    #[test]
    fn sync_library_play_sound_decodes_and_renders_every_routing_mode() {
        let dir = std::env::temp_dir().join(format!("deckpad-daemon-sync-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let wav_path = dir.join("synced.wav");
        write_pcm16_wav(&wav_path, 48_000, 2, 4_800);
        let library_path = dir.join("library.json");
        let sound_id = SoundId::new();
        let library = SoundLibrary {
            sounds: vec![SoundEntry {
                id: sound_id,
                index: 1,
                title: "Synced".into(),
                path: wav_path,
                duration_ms: Some(100),
                hotkey: None,
                category_id: None,
                edit: SoundEdit::default(),
            }],
            categories: Vec::new(),
        };
        let mut state = DaemonState::default();
        state.library_path = Some(library_path.clone());
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SyncLibrary {
                    library: library.clone(),
                },
            ),
            DaemonResponse::Ok
        );
        assert_eq!(SoundLibrary::load_json(&library_path).unwrap(), library);
        assert_eq!(state.sounds[0].id, sound_id);

        for (routing, expect_mic, expect_speakers) in [
            (RoutingTarget::SpeakersOnly, false, true),
            (RoutingTarget::MicAndSpeakers, true, true),
            (RoutingTarget::MicOnly, true, false),
        ] {
            assert_eq!(
                dispatch_ipc(
                    &mut state,
                    DaemonCommand::PlaySound {
                        sound_id,
                        routing: Some(routing),
                    },
                ),
                DaemonResponse::Ok
            );
            let mut engine = state.playback_engine.lock().unwrap();
            let mic_in = vec![0.0f32; 512 * 2];
            let mut mic_out = vec![0.0f32; 512 * 2];
            let mut speaker_out = vec![0.0f32; 512 * 2];
            assert_eq!(
                engine.render_block(&mic_in, &mut mic_out, &mut speaker_out),
                512
            );
            assert_eq!(
                mic_out.iter().any(|&sample| sample != 0.0),
                expect_mic,
                "unexpected mic output for {routing:?}"
            );
            assert_eq!(
                speaker_out.iter().any(|&sample| sample != 0.0),
                expect_speakers,
                "unexpected speaker output for {routing:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_stream_failure_is_reported_in_status_and_ipc_error() {
        let mut state = state_with_sounds();
        state.cpal_backend = Some(std::sync::Arc::new(Mutex::new(CpalBackend::new())));
        let missing = "DeckPad Missing Output Device (test)";
        let response = dispatch_ipc(
            &mut state,
            DaemonCommand::SetAudioDevices {
                input_device: None,
                output_device: Some(missing.into()),
                mic_output_device: None,
            },
        );
        let DaemonResponse::Error(message) = response else {
            panic!("expected audio device error, got {response:?}");
        };
        assert!(message.contains(missing), "unexpected error: {message}");

        let status = state.status();
        assert!(!status.audio_stream_active);
        assert!(
            status
                .audio_error
                .as_deref()
                .is_some_and(|error| error.contains(missing)),
            "unexpected audio_error: {:?}",
            status.audio_error
        );

        let DaemonResponse::Status(status) = dispatch_ipc(&mut state, DaemonCommand::GetStatus)
        else {
            panic!("expected status response");
        };
        assert!(!status.audio_stream_active);
        assert!(status.audio_error.is_some());
    }

    #[test]
    fn failed_audio_device_switch_keeps_prior_config_and_reports_active_stream() {
        let mut state = state_with_sounds();
        state.config.audio.input_device = Some("Previous Mic".into());
        state.config.audio.output_device = Some("Previous Speakers".into());
        let dir = std::env::temp_dir().join(format!("deckpad-daemon-audio-{}", Uuid::new_v4()));
        let path = dir.join("config.toml");
        state.config_path = Some(path.clone());
        state.save_config();

        let backend = std::sync::Arc::new(Mutex::new(CpalBackend::new()));
        let started = backend
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .start_playback_stream(Arc::clone(&state.playback_engine));
        if started.is_err() {
            // No usable output device in this environment to keep an active prior stream.
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        state.cpal_backend = Some(std::sync::Arc::clone(&backend));

        let missing = "DeckPad Missing Output Device (test)";
        let response = dispatch_ipc(
            &mut state,
            DaemonCommand::SetAudioDevices {
                input_device: Some("New Mic".into()),
                output_device: Some(missing.into()),
                mic_output_device: None,
            },
        );
        let DaemonResponse::Error(message) = response else {
            panic!("expected audio device error, got {response:?}");
        };
        assert!(message.contains(missing), "unexpected error: {message}");

        assert_eq!(
            state.config.audio.input_device.as_deref(),
            Some("Previous Mic")
        );
        assert_eq!(
            state.config.audio.output_device.as_deref(),
            Some("Previous Speakers")
        );
        assert_eq!(AppConfig::load_from_file(&path).unwrap(), state.config);

        let stream_active = backend
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .is_playback_stream_active();
        let status = state.status();
        assert!(stream_active, "prior stream should still be running");
        assert_eq!(status.audio_stream_active, stream_active);
        assert!(
            status
                .audio_error
                .as_deref()
                .is_some_and(|error| error.contains(missing)),
            "unexpected audio_error: {:?}",
            status.audio_error
        );

        backend
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .stop_playback_stream();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deck_uploads_render_current_playback_state() {
        let mut state = state_with_sounds();
        let probe = connect_mock_mk2(&mut state, "mk2-1");
        state.playback.status = PlayStatus::Playing;
        state.playback.active_sound_id = Some(state.sounds[0].id);
        state.playback.duration_ms = 1_000;
        state.playback.position_ms = 500;
        state.mic_muted = true;

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::BindAndUploadDeckKey {
                    deck_id: "mk2-1".into(),
                    key_index: 0,
                    label: "One".into(),
                    color_hex: "#112233".into(),
                    sound_index: Some(1),
                },
            ),
            DaemonResponse::Ok
        );
        let active_bind = key_jpeg(&probe.take_written_reports(), 0);
        assert!(!active_bind.is_empty());

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::PushDeckToHardware {
                    deck_id: "mk2-1".into(),
                },
            ),
            DaemonResponse::Ok
        );
        let active_push = key_jpeg(&probe.take_written_reports(), 0);
        assert_eq!(active_push, active_bind);

        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::StopAll),
            DaemonResponse::Ok
        );
        state.mic_muted = false;
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::PushDeckToHardware {
                    deck_id: "mk2-1".into(),
                },
            ),
            DaemonResponse::Ok
        );
        let idle_push = key_jpeg(&probe.take_written_reports(), 0);
        assert_ne!(active_push, idle_push);

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::BindAndUploadDeckKey {
                    deck_id: "mk2-1".into(),
                    key_index: 0,
                    label: "One".into(),
                    color_hex: "#112233".into(),
                    sound_index: Some(1),
                },
            ),
            DaemonResponse::Ok
        );
        let idle_bind = key_jpeg(&probe.take_written_reports(), 0);
        assert_eq!(idle_bind, idle_push);
    }

    #[test]
    fn framed_round_trip_covers_every_daemon_command() {
        let mut state = state_with_sounds();
        state.backend_name = "test-backend".to_string();
        let first_sound_id = state.sounds[0].id;

        let commands = vec![
            DaemonCommand::Ping,
            DaemonCommand::GetStatus,
            DaemonCommand::PlayIndex {
                index: 2,
                routing: Some(RoutingTarget::MicOnly),
            },
            DaemonCommand::StopAll,
            DaemonCommand::PlaySound {
                sound_id: first_sound_id,
                routing: Some(RoutingTarget::SpeakersOnly),
            },
            DaemonCommand::TogglePause,
            DaemonCommand::SetMasterVolumeDb(-6.0),
            DaemonCommand::SetMicMuted(true),
            DaemonCommand::TriggerDeckKey {
                deck_id: "missing".to_string(),
                key_index: 0,
            },
            DaemonCommand::GetStatus,
        ];

        let mut incoming = Vec::new();
        for command in &commands {
            write_frame(&mut incoming, command).unwrap();
        }
        struct InspectStream {
            incoming: std::io::Cursor<Vec<u8>>,
            written: std::sync::Arc<Mutex<Vec<u8>>>,
        }
        impl Read for InspectStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.incoming.read(buf)
            }
        }
        impl Write for InspectStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.written.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let stream = InspectStream {
            incoming: std::io::Cursor::new(incoming),
            written: std::sync::Arc::clone(&written),
        };
        handle_ipc_connection(&mut state, stream).unwrap();
        let responses = decode_all_responses(&written.lock().unwrap());

        assert_eq!(responses.len(), commands.len());
        assert_eq!(responses[0], DaemonResponse::Pong);
        assert!(matches!(responses[1], DaemonResponse::Status(_)));
        assert_eq!(responses[2], DaemonResponse::Ok);
        assert_eq!(responses[3], DaemonResponse::Ok);
        assert_eq!(responses[4], DaemonResponse::Ok);
        assert_eq!(responses[5], DaemonResponse::Ok);
        assert_eq!(responses[6], DaemonResponse::Ok);
        assert_eq!(responses[7], DaemonResponse::Ok);
        assert!(matches!(responses[8], DaemonResponse::Error(_)));

        let DaemonResponse::Status(status) = &responses[9] else {
            panic!("expected status response");
        };
        assert_eq!(status.backend_name, "test-backend");
        assert_eq!(status.active_sounds, 1);
        assert!(status.is_paused);
        assert!(status.mic_muted);
        assert!((status.master_volume_db + 6.0).abs() < 1e-6);
        assert!(status.connected_decks.is_empty());
    }

    #[test]
    fn play_commands_validate_and_update_state() {
        let mut state = state_with_sounds();
        let sound_id = state.sounds[1].id;

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::PlayIndex {
                    index: 2,
                    routing: None,
                }
            ),
            DaemonResponse::Ok
        );
        assert_eq!(state.playback.active_sound_index, Some(2));
        assert_eq!(state.playback.active_sound_id, Some(sound_id));

        assert!(matches!(
            dispatch_ipc(&mut state, DaemonCommand::PlayIndex { index: 0, routing: None }),
            DaemonResponse::Error(_)
        ));
        assert!(matches!(
            dispatch_ipc(&mut state, DaemonCommand::PlayIndex { index: 3, routing: None }),
            DaemonResponse::Error(_)
        ));

        let unknown = SoundId::new();
        assert!(matches!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::PlaySound {
                    sound_id: unknown,
                    routing: None,
                }
            ),
            DaemonResponse::Error(_)
        ));

        // TogglePause on active playback, then on stopped playback (no-op Ok).
        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::TogglePause),
            DaemonResponse::Ok
        );
        assert_eq!(state.playback.status, PlayStatus::Paused);
        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::StopAll),
            DaemonResponse::Ok
        );
        assert_eq!(state.playback.status, PlayStatus::Stopped);
        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::TogglePause),
            DaemonResponse::Ok
        );
        assert_eq!(state.playback.status, PlayStatus::Stopped);
    }

    #[test]
    fn trigger_deck_key_runs_bound_action() {
        let mut state = state_with_sounds();
        let sound_id = state.sounds[0].id;

        let mut keys = BTreeMap::new();
        keys.insert(
            0usize,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::PlaySound {
                    sound_id,
                    routing: Some(RoutingTarget::MicOnly),
                },
            },
        );
        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Test".into(),
            device_kind: DeckDeviceKind::Virtual { rows: 2, cols: 2 },
            pages: vec![DeckPage {
                id: Uuid::new_v4(),
                name: "Main".into(),
                keys,
                dials: Default::default(),
            }],
        };
        state.decks.register_deck(
            ConnectedDeck {
                id: "virtual-0".into(),
                serial: None,
                kind: DeckDeviceKind::Virtual { rows: 2, cols: 2 },
                active_page: 0,
            },
            profile,
        );

        let status = state.status();
        assert_eq!(status.connected_decks, vec!["virtual-0".to_string()]);

        let response = dispatch_ipc(
            &mut state,
            DaemonCommand::TriggerDeckKey {
                deck_id: "virtual-0".into(),
                key_index: 0,
            },
        );
        assert_eq!(response, DaemonResponse::Ok);
        assert_eq!(state.playback.status, PlayStatus::Playing);
        assert_eq!(state.playback.active_sound_id, Some(sound_id));
        assert_eq!(state.routing, RoutingTarget::MicOnly);
    }

    #[test]
    fn status_reflects_stopped_initial_state() {
        let mut state = state_with_sounds();
        let response = dispatch_ipc(&mut state, DaemonCommand::GetStatus);
        let DaemonResponse::Status(status) = response else {
            panic!("expected status");
        };
        let expected = DaemonStatus {
            backend_name: String::new(),
            active_sounds: 0,
            is_paused: false,
            mic_muted: false,
            master_volume_db: 0.0,
            connected_decks: Vec::new(),
            audio_stream_active: false,
            audio_error: None,
        };
        assert_eq!(status, expected);
    }

    #[test]
    fn malformed_frame_returns_json_error() {
        let mut state = state_with_sounds();
        let mut bad_payload = Vec::new();
        let json = b"{not json";
        bad_payload.extend_from_slice(&(json.len() as u32).to_le_bytes());
        bad_payload.extend_from_slice(json);
        let stream = MemoryStream::new(bad_payload);
        assert!(matches!(
            handle_ipc_connection(&mut state, stream),
            Err(IpcError::Json(_))
        ));
    }

    #[test]
    fn shared_handler_round_trips_frames() {
        let state = Mutex::new(state_with_sounds());
        let mut incoming = Vec::new();
        write_frame(&mut incoming, &DaemonCommand::Ping).unwrap();
        write_frame(&mut incoming, &DaemonCommand::StopAll).unwrap();

        struct SharedStream {
            incoming: std::io::Cursor<Vec<u8>>,
            written: std::sync::Arc<Mutex<Vec<u8>>>,
        }
        impl Read for SharedStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.incoming.read(buf)
            }
        }
        impl Write for SharedStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.written.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let stream = SharedStream {
            incoming: std::io::Cursor::new(incoming),
            written: std::sync::Arc::clone(&written),
        };
        handle_ipc_connection_shared(&state, stream).unwrap();
        let responses = decode_all_responses(&written.lock().unwrap());
        assert_eq!(responses, vec![DaemonResponse::Pong, DaemonResponse::Ok]);
    }

    #[test]
    fn encode_frame_matches_read_frame_contract() {
        let frame = encode_frame(&DaemonCommand::Ping).unwrap();
        let decoded: DaemonCommand = decode_frame(&frame).unwrap();
        assert_eq!(decoded, DaemonCommand::Ping);
    }

    fn connect_mock_mk2(state: &mut DaemonState, deck_id: &str) -> MemoryTransport {
        let transport = MemoryTransport::new();
        let probe = transport.clone();
        let kind = DeckDeviceKind::ElgatoMk2;
        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Stream Deck MK.2".into(),
            device_kind: kind,
            pages: vec![DeckPage {
                id: Uuid::new_v4(),
                name: "Main".into(),
                keys: BTreeMap::new(), dials: Default::default()
            }],
        };
        state
            .decks
            .connect_deck(
                ConnectedDeck {
                    id: deck_id.into(),
                    serial: Some("SER-MK2".into()),
                    kind,
                    active_page: 0,
                },
                Box::new(transport),
                profile,
            )
            .unwrap();
        probe
    }

    fn mk2_key_report(pressed: &[usize]) -> Vec<u8> {
        let mut raw = vec![0u8; 4 + 15];
        raw[0] = 0x01;
        for &key_index in pressed {
            raw[4 + key_index] = 1;
        }
        raw
    }

    #[test]
    fn config_commands_round_trip_and_persist() {
        let mut state = state_with_sounds();
        state.sounds[0].hotkey = Some("F2".into());
        let initial = match dispatch_ipc(&mut state, DaemonCommand::GetConfig) {
            DaemonResponse::Config(config) => config,
            other => panic!("unexpected response: {other:?}"),
        };
        assert_eq!(initial, state.config);

        let dir = std::env::temp_dir().join(format!("deckpad-daemon-config-{}", Uuid::new_v4()));
        let path = dir.join("config.toml");
        state.config_path = Some(path.clone());

        state.hotkeys.clear();
        let mut updated = AppConfig::default();
        updated.audio.master_volume_db = -6.0;
        updated.audio.mute_mic_during_playback = true;
        updated.hotkeys.ptt_key = Some("F13".into());
        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::UpdateConfig(updated.clone())),
            DaemonResponse::Ok
        );
        assert_eq!(state.config, updated);
        assert_eq!(state.master_volume, 50);
        assert!((state.master_volume_db + 6.0).abs() < 1e-6);
        assert_eq!(state.ptt.key(), Some(0x7C));
        assert!(state.ptt.mode() == crate::ptt::PttMode::PressAndHold);
        let f2 = HotkeyBinding::parse("F2").unwrap();
        assert_eq!(
            state.hotkeys.target_for(f2),
            Some(HotkeyTarget::SoundId(state.sounds[0].id))
        );
        assert!(state.playback_engine.lock().unwrap().config().block_voice);
        assert_eq!(AppConfig::load_from_file(&path).unwrap(), updated);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_audio_devices_updates_config_and_saves() {
        let mut state = state_with_sounds();
        let dir = std::env::temp_dir().join(format!("deckpad-daemon-ipc-{}", Uuid::new_v4()));
        let path = dir.join("config.toml");
        state.config_path = Some(path.clone());

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SetAudioDevices {
                    input_device: Some("Mic (USB)".into()),
                    output_device: Some("Speakers (USB)".into()),
                    mic_output_device: Some("SFX (Elgato Virtual Audio)".into()),
                }
            ),
            DaemonResponse::Ok
        );
        assert_eq!(state.config.audio.input_device.as_deref(), Some("Mic (USB)"));
        assert_eq!(
            state.config.audio.output_device.as_deref(),
            Some("Speakers (USB)")
        );
        let saved = AppConfig::load_from_file(&path).unwrap();
        assert_eq!(saved, state.config);

        // With no live backend attached, changing devices only updates persisted config.
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SetAudioDevices {
                    input_device: None,
                    output_device: None,
                    mic_output_device: None,
                }
            ),
            DaemonResponse::Ok
        );
        assert_eq!(state.config.audio.input_device, None);
        assert_eq!(state.config.audio.output_device, None);
        assert_eq!(AppConfig::load_from_file(&path).unwrap(), state.config);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_audio_devices_maps_cpal_enumeration() {
        let mut state = state_with_sounds();
        let response = dispatch_ipc(&mut state, DaemonCommand::ListAudioDevices);
        let DaemonResponse::AudioDevices(devices) = response else {
            panic!("expected audio devices, got {response:?}");
        };
        let mut default_inputs = 0;
        let mut default_outputs = 0;
        for device in &devices {
            assert!(!device.id.is_empty());
            assert!(!device.name.is_empty());
            assert!(device.is_input || device.is_output);
            assert!(!(device.is_input && device.is_output));
            if device.is_default && device.is_input {
                default_inputs += 1;
            }
            if device.is_default && device.is_output {
                default_outputs += 1;
            }
        }
        assert!(default_inputs <= 1);
        assert!(default_outputs <= 1);

        if let Some(output) = devices.iter().find(|device| device.is_output) {
            let mut configured = state_with_sounds();
            configured.config.audio.output_device = Some(output.name.clone());
            let response = dispatch_ipc(&mut configured, DaemonCommand::ListAudioDevices);
            let DaemonResponse::AudioDevices(listed) = response else {
                panic!("expected audio devices, got {response:?}");
            };
            let defaults: Vec<&IpcAudioDevice> = listed
                .iter()
                .filter(|device| device.is_output && device.is_default)
                .collect();
            assert_eq!(defaults.len(), 1);
            assert_eq!(defaults[0].name, output.name);
        }
    }

    #[test]
    fn physical_deck_ipc_drives_mock_mk2_hardware() {
        let mut state = state_with_sounds();
        let sound_id = state.sounds[1].id;
        let probe = connect_mock_mk2(&mut state, "mk2-1");

        let response = dispatch_ipc(&mut state, DaemonCommand::ListPhysicalDecks);
        let DaemonResponse::PhysicalDecks {
            decks,
            elgato_software_running,
        } = response
        else {
            panic!("expected physical decks, got {response:?}");
        };
        #[cfg(not(windows))]
        assert!(!elgato_software_running);
        #[cfg(windows)]
        let _ = elgato_software_running;
        assert_eq!(decks.len(), 1);
        let deck = &decks[0];
        assert_eq!(deck.id, "mk2-1");
        assert_eq!(deck.name, "Stream Deck MK.2");
        assert_eq!(deck.kind, DeckDeviceKind::ElgatoMk2);
        assert_eq!(deck.serial.as_deref(), Some("SER-MK2"));
        assert_eq!((deck.rows, deck.cols), (3, 5));
        assert_eq!(deck.brightness, 80);

        // Brightness writes the v2 feature report and updates the reported value.
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SetDeckBrightness {
                    deck_id: "mk2-1".into(),
                    percent: 55,
                }
            ),
            DaemonResponse::Ok
        );
        let feature_reports = probe.take_written_feature_reports();
        assert_eq!(feature_reports.len(), 1);
        assert_eq!(feature_reports[0].len(), 32);
        assert_eq!(&feature_reports[0][..3], &[0x03, 0x08, 55]);
        let DaemonResponse::PhysicalDecks { decks, .. } =
            dispatch_ipc(&mut state, DaemonCommand::ListPhysicalDecks)
        else {
            panic!("expected physical decks");
        };
        assert_eq!(decks[0].brightness, 55);

        // Bind + upload renders the key immediately over HID.
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::BindAndUploadDeckKey {
                    deck_id: "mk2-1".into(),
                    key_index: 1,
                    label: "Two".into(),
                    color_hex: "#ff8800".into(),
                    sound_index: Some(2),
                }
            ),
            DaemonResponse::Ok
        );
        let bound = state.decks.resolve_key("mk2-1", 1).expect("key bound");
        assert_eq!(bound.visual.label, "Two");
        assert_eq!(bound.visual.background_hex.as_deref(), Some("#ff8800"));
        assert_eq!(
            bound.action,
            DeckAction::PlaySound {
                sound_id,
                routing: None
            }
        );
        let reports = probe.take_written_reports();
        assert!(!reports.is_empty());
        assert!(
            reports
                .iter()
                .all(|report| report.len() == 1024 && report[..3] == [0x02, 0x07, 1])
        );
        assert_eq!(reports.last().unwrap()[3], 1);

        // Soundless binding still sets visual metadata and uploads, and pressing is inert.
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::BindAndUploadDeckKey {
                    deck_id: "mk2-1".into(),
                    key_index: 2,
                    label: "Blank".into(),
                    color_hex: "#112233".into(),
                    sound_index: None,
                }
            ),
            DaemonResponse::Ok
        );
        assert_eq!(
            state.decks.resolve_key("mk2-1", 2).unwrap().visual.label,
            "Blank"
        );
        assert!(!probe.take_written_reports().is_empty());
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::TriggerDeckKey {
                    deck_id: "mk2-1".into(),
                    key_index: 2,
                }
            ),
            DaemonResponse::Ok
        );
        assert_eq!(state.playback.status, PlayStatus::Stopped);

        // Pressing the bound key plays its sound through trigger_deck_key.
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::TriggerDeckKey {
                    deck_id: "mk2-1".into(),
                    key_index: 1,
                }
            ),
            DaemonResponse::Ok
        );
        assert_eq!(state.playback.active_sound_id, Some(sound_id));
        assert_eq!(state.playback.status, PlayStatus::Playing);
        dispatch_ipc(&mut state, DaemonCommand::StopAll);

        // Push uploads all 15 MK.2 keys on the active page.
        probe.take_written_reports();
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::PushDeckToHardware {
                    deck_id: "mk2-1".into(),
                }
            ),
            DaemonResponse::Ok
        );
        let pushed = probe.take_written_reports();
        let keys: BTreeSet<u8> = pushed.iter().map(|report| report[2]).collect();
        assert_eq!(keys, (0..15u8).collect());
        assert!(
            pushed
                .iter()
                .all(|report| report.len() == 1024 && report[..2] == [0x02, 0x07])
        );

        // Reset sends the v2 reset feature report.
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::ResetPhysicalDeck {
                    deck_id: "mk2-1".into(),
                }
            ),
            DaemonResponse::Ok
        );
        let reset = probe.take_written_feature_reports();
        assert_eq!(reset.len(), 1);
        assert_eq!(reset[0].len(), 32);
        assert_eq!(&reset[0][..2], &[0x03, 0x02]);

        // Unknown deck errors for every physical deck command.
        for command in [
            DaemonCommand::SetDeckBrightness {
                deck_id: "missing".into(),
                percent: 50,
            },
            DaemonCommand::BindAndUploadDeckKey {
                deck_id: "missing".into(),
                key_index: 0,
                label: "x".into(),
                color_hex: "#000000".into(),
                sound_index: None,
            },
            DaemonCommand::PushDeckToHardware {
                deck_id: "missing".into(),
            },
            DaemonCommand::ResetPhysicalDeck {
                deck_id: "missing".into(),
            },
            DaemonCommand::SyncDeckProfile {
                deck_id: "missing".into(),
                profile: DeckProfile {
                    id: Uuid::new_v4(),
                    name: "Missing".into(),
                    device_kind: DeckDeviceKind::ElgatoMk2,
                    pages: Vec::new(),
                },
            },
            DaemonCommand::SetDeckPage {
                deck_id: "missing".into(),
                page_index: 0,
            },
            DaemonCommand::BindDeckKey {
                deck_id: "missing".into(),
                page_index: 0,
                key_index: 0,
                key: DeckKey {
                    visual: KeyVisual::default(),
                    action: DeckAction::StopAll,
                },
            },
            DaemonCommand::ClearDeckKey {
                deck_id: "missing".into(),
                page_index: 0,
                key_index: 0,
            },
        ] {
            assert!(matches!(
                dispatch_ipc(&mut state, command),
                DaemonResponse::Error(_)
            ));
        }
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::GetDeckProfile {
                    deck_id: "missing".into(),
                }
            ),
            DaemonResponse::DeckProfile {
                profile: None,
                active_page: 0,
            }
        );
    }

    fn key_with_label(label: &str, action: DeckAction) -> DeckKey {
        DeckKey {
            visual: KeyVisual {
                label: label.into(),
                ..KeyVisual::default()
            },
            action,
        }
    }

    #[test]
    fn sync_deck_profile_navigates_pages_on_mock_hardware_and_persists() {
        let dir = std::env::temp_dir().join(format!("deckpad-daemon-decks-{}", Uuid::new_v4()));
        let decks_path = dir.join("decks.json");
        let mut state = state_with_sounds();
        state.decks_path = Some(decks_path.clone());
        let sound_id = state.sounds[1].id;
        let probe = connect_mock_mk2(&mut state, "mk2-1");

        let mut page0_keys = BTreeMap::new();
        page0_keys.insert(
            0usize,
            DeckKey {
                visual: KeyVisual {
                    label: "Folder".into(),
                    background_hex: Some("#112233".into()),
                    ..KeyVisual::default()
                },
                action: DeckAction::SwitchPage { page_index: 1 },
            },
        );
        page0_keys.insert(
            5usize,
            key_with_label(
                "HomeOnly",
                DeckAction::PlaySound {
                    sound_id,
                    routing: None,
                },
            ),
        );
        let mut page1_keys = BTreeMap::new();
        page1_keys.insert(
            0usize,
            DeckKey {
                visual: KeyVisual {
                    label: "Play".into(),
                    background_hex: Some("#ff8800".into()),
                    ..KeyVisual::default()
                },
                action: DeckAction::PlaySound {
                    sound_id,
                    routing: None,
                },
            },
        );
        page1_keys.insert(
            1usize,
            key_with_label("Back", DeckAction::SwitchPage { page_index: 0 }),
        );
        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Two Pages".into(),
            device_kind: DeckDeviceKind::ElgatoMk2,
            pages: vec![
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Home".into(),
                    keys: page0_keys, dials: Default::default()
                },
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Folder".into(),
                    keys: page1_keys, dials: Default::default()
                },
            ],
        };

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SyncDeckProfile {
                    deck_id: "mk2-1".into(),
                    profile: profile.clone(),
                },
            ),
            DaemonResponse::Ok
        );
        assert_eq!(
            DeckStore::load_from_file(&decks_path).unwrap().profiles,
            vec![profile.clone()]
        );
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::GetDeckProfile {
                    deck_id: "mk2-1".into(),
                },
            ),
            DaemonResponse::DeckProfile {
                profile: Some(profile.clone()),
                active_page: 0,
            }
        );
        let (decks, _) = state.list_physical_decks();
        assert_eq!(decks[0].active_page, 0);

        let page0_reports = probe.take_written_reports();
        let page0_keys_uploaded: BTreeSet<u8> = page0_reports.iter().map(|r| r[2]).collect();
        assert_eq!(page0_keys_uploaded, (0..15u8).collect());
        let page0_folder_jpeg = key_jpeg(&page0_reports, 0);
        let page0_home_only_jpeg = key_jpeg(&page0_reports, 5);
        let blank_jpeg = key_jpeg(&page0_reports, 1);
        assert!(!page0_folder_jpeg.is_empty());
        assert!(!page0_home_only_jpeg.is_empty());
        assert_ne!(page0_home_only_jpeg, blank_jpeg);

        let state = Arc::new(Mutex::new(state));
        let mut previous = HashMap::new();
        probe.push_input_report(mk2_key_report(&[0]));
        poll_physical_decks_once(&state, &mut previous);
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.decks.active_page("mk2-1"), Some(1));
            let (decks, _) = guard.list_physical_decks();
            assert_eq!(decks[0].active_page, 1);
        }
        let page1_reports = probe.take_written_reports();
        let page1_keys_uploaded: BTreeSet<u8> = page1_reports.iter().map(|r| r[2]).collect();
        assert_eq!(page1_keys_uploaded, (0..15u8).collect());
        let page1_play_jpeg = key_jpeg(&page1_reports, 0);
        assert!(!page1_play_jpeg.is_empty());
        assert_ne!(page1_play_jpeg, page0_folder_jpeg);
        assert_eq!(
            key_jpeg(&page1_reports, 5),
            blank_jpeg,
            "empty slot on page 1 must overwrite page 0's icon"
        );

        probe.push_input_report(mk2_key_report(&[]));
        poll_physical_decks_once(&state, &mut previous);
        probe.push_input_report(mk2_key_report(&[1]));
        poll_physical_decks_once(&state, &mut previous);
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.decks.active_page("mk2-1"), Some(0));
            let (decks, _) = guard.list_physical_decks();
            assert_eq!(decks[0].active_page, 0);
        }
        let back_reports = probe.take_written_reports();
        let back_keys_uploaded: BTreeSet<u8> = back_reports.iter().map(|r| r[2]).collect();
        assert_eq!(back_keys_uploaded, (0..15u8).collect());
        assert_eq!(key_jpeg(&back_reports, 0), page0_folder_jpeg);
        assert_eq!(key_jpeg(&back_reports, 5), page0_home_only_jpeg);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bind_deck_key_persists_and_updates_profile() {
        let dir = std::env::temp_dir().join(format!("deckpad-daemon-bind-{}", Uuid::new_v4()));
        let decks_path = dir.join("decks.json");
        let mut state = state_with_sounds();
        state.decks_path = Some(decks_path.clone());
        let sound_id = state.sounds[0].id;
        let probe = connect_mock_mk2(&mut state, "mk2-1");
        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Two Pages".into(),
            device_kind: DeckDeviceKind::ElgatoMk2,
            pages: vec![
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Home".into(),
                    keys: BTreeMap::new(), dials: Default::default()
                },
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Folder".into(),
                    keys: BTreeMap::new(), dials: Default::default()
                },
            ],
        };
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SyncDeckProfile {
                    deck_id: "mk2-1".into(),
                    profile: profile.clone(),
                },
            ),
            DaemonResponse::Ok
        );
        probe.take_written_reports();

        let folder_key = DeckKey {
            visual: KeyVisual {
                label: "Clap".into(),
                icon_path: Some(PathBuf::from(r"C:\icons\clap.png")),
                background_hex: Some("#00ff00".into()),
                text_color_hex: Some("#ffffff".into()),
                show_progress: true,
            },
            action: DeckAction::PlaySound {
                sound_id,
                routing: Some(RoutingTarget::MicOnly),
            },
        };
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::BindDeckKey {
                    deck_id: "mk2-1".into(),
                    page_index: 1,
                    key_index: 3,
                    key: folder_key.clone(),
                },
            ),
            DaemonResponse::Ok
        );
        assert!(
            probe.take_written_reports().is_empty(),
            "binding an inactive page must not upload to hardware"
        );
        let DaemonResponse::DeckProfile {
            profile: Some(updated),
            active_page,
        } = dispatch_ipc(
            &mut state,
            DaemonCommand::GetDeckProfile {
                deck_id: "mk2-1".into(),
            },
        )
        else {
            panic!("expected profile response");
        };
        assert_eq!(active_page, 0);
        assert_eq!(updated.pages[1].keys.get(&3), Some(&folder_key));
        assert_eq!(updated.pages[0].keys.get(&3), None);
        let saved = DeckStore::load_from_file(&decks_path).unwrap();
        assert_eq!(saved.profiles.len(), 1);
        assert_eq!(saved.profiles[0].pages[1].keys.get(&3), Some(&folder_key));

        let active_key = key_with_label(
            "One",
            DeckAction::PlaySound {
                sound_id,
                routing: None,
            },
        );
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::BindDeckKey {
                    deck_id: "mk2-1".into(),
                    page_index: 0,
                    key_index: 0,
                    key: active_key.clone(),
                },
            ),
            DaemonResponse::Ok
        );
        let reports = probe.take_written_reports();
        assert!(!reports.is_empty());
        assert!(reports.iter().all(|report| report[2] == 0));
        assert_eq!(
            DeckStore::load_from_file(&decks_path)
                .unwrap()
                .profiles[0]
                .pages[0]
                .keys
                .get(&0),
            Some(&active_key)
        );

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SetDeckPage {
                    deck_id: "mk2-1".into(),
                    page_index: 1,
                },
            ),
            DaemonResponse::Ok
        );
        let page1_reports = probe.take_written_reports();
        let keys_uploaded: BTreeSet<u8> = page1_reports.iter().map(|report| report[2]).collect();
        assert_eq!(keys_uploaded, (0..15u8).collect());
        assert!(matches!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::GetDeckProfile {
                    deck_id: "mk2-1".into(),
                },
            ),
            DaemonResponse::DeckProfile {
                active_page: 1,
                ..
            }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_deck_key_preserves_active_page_persists_and_blanks_hardware() {
        let dir = std::env::temp_dir().join(format!("deckpad-daemon-clear-{}", Uuid::new_v4()));
        let decks_path = dir.join("decks.json");
        fs::create_dir_all(&dir).unwrap();
        let mut state = state_with_sounds();
        state.decks_path = Some(decks_path.clone());
        let sound_id = state.sounds[0].id;
        let probe = connect_mock_mk2(&mut state, "mk2-1");

        let mut page0_keys = BTreeMap::new();
        page0_keys.insert(
            0usize,
            key_with_label(
                "Home",
                DeckAction::PlaySound {
                    sound_id,
                    routing: None,
                },
            ),
        );
        let mut page1_keys = BTreeMap::new();
        page1_keys.insert(
            0usize,
            key_with_label(
                "Page1",
                DeckAction::PlaySound {
                    sound_id,
                    routing: None,
                },
            ),
        );
        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Two Pages".into(),
            device_kind: DeckDeviceKind::ElgatoMk2,
            pages: vec![
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Home".into(),
                    keys: page0_keys, dials: Default::default()
                },
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Folder".into(),
                    keys: page1_keys, dials: Default::default()
                },
            ],
        };
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SyncDeckProfile {
                    deck_id: "mk2-1".into(),
                    profile: profile.clone(),
                },
            ),
            DaemonResponse::Ok
        );
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::SetDeckPage {
                    deck_id: "mk2-1".into(),
                    page_index: 1,
                },
            ),
            DaemonResponse::Ok
        );
        probe.take_written_reports();
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::PushDeckToHardware {
                    deck_id: "mk2-1".into(),
                },
            ),
            DaemonResponse::Ok
        );
        let before = probe.take_written_reports();
        let bound_jpeg = key_jpeg(&before, 0);
        let blank_jpeg = key_jpeg(&before, 1);
        assert!(!bound_jpeg.is_empty());
        assert_ne!(bound_jpeg, blank_jpeg);

        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::ClearDeckKey {
                    deck_id: "mk2-1".into(),
                    page_index: 1,
                    key_index: 0,
                },
            ),
            DaemonResponse::Ok
        );

        assert_eq!(state.decks.active_page("mk2-1"), Some(1));
        let DaemonResponse::DeckProfile {
            profile: Some(updated),
            active_page,
        } = dispatch_ipc(
            &mut state,
            DaemonCommand::GetDeckProfile {
                deck_id: "mk2-1".into(),
            },
        )
        else {
            panic!("expected profile response");
        };
        assert_eq!(active_page, 1);
        assert_eq!(updated.pages[1].keys.get(&0), None);
        assert!(updated.pages[0].keys.contains_key(&0));

        let saved = DeckStore::load_from_file(&decks_path).unwrap();
        assert_eq!(saved.profiles[0].pages[1].keys.get(&0), None);
        assert!(saved.profiles[0].pages[0].keys.contains_key(&0));
        assert_eq!(saved.bindings.get("mk2-1"), Some(&profile.id));

        let reports = probe.take_written_reports();
        assert!(!reports.is_empty());
        assert!(
            reports
                .iter()
                .all(|report| report.len() == 1024 && report[2] == 0)
        );
        assert_eq!(key_jpeg(&reports, 0), blank_jpeg);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn physical_deck_poll_dispatches_rising_edge_presses() {
        let mut state = state_with_sounds();
        let sound_id = state.sounds[0].id;
        let probe = connect_mock_mk2(&mut state, "mk2-1");
        state
            .decks
            .set_key_binding(
                "mk2-1",
                0,
                0,
                DeckKey {
                    visual: KeyVisual::default(),
                    action: DeckAction::PlaySound {
                        sound_id,
                        routing: None,
                    },
                },
            )
            .unwrap();
        let state = Arc::new(Mutex::new(state));
        let mut previous = HashMap::new();

        probe.push_input_report(mk2_key_report(&[0]));
        poll_physical_decks_once(&state, &mut previous);
        assert_eq!(state.lock().unwrap().playback.active_sound_id, Some(sound_id));
        assert_eq!(state.lock().unwrap().playback.status, PlayStatus::Playing);

        // A held key does not re-trigger on the next report.
        state.lock().unwrap().stop_playback();
        poll_physical_decks_once(&state, &mut previous);
        assert_eq!(state.lock().unwrap().playback.status, PlayStatus::Stopped);

        // Release then press again triggers another rising edge.
        probe.push_input_report(mk2_key_report(&[]));
        poll_physical_decks_once(&state, &mut previous);
        assert_eq!(state.lock().unwrap().playback.status, PlayStatus::Stopped);
        probe.push_input_report(mk2_key_report(&[0]));
        poll_physical_decks_once(&state, &mut previous);
        assert_eq!(state.lock().unwrap().playback.active_sound_id, Some(sound_id));
    }

    #[test]
    fn refresh_physical_decks_returns_current_deck_list() {
        let mut state = state_with_sounds();
        let _probe = connect_mock_mk2(&mut state, "mk2-1");
        let response = dispatch_ipc(&mut state, DaemonCommand::RefreshPhysicalDecks);
        match response {
            DaemonResponse::PhysicalDecks { decks, .. } => {
                assert!(decks.iter().any(|deck| deck.id == "mk2-1"));
            }
            DaemonResponse::Error(_) => {
                // HID enumeration can be unavailable in constrained environments; the mock deck remains.
                let (decks, _) = state.list_physical_decks();
                assert!(decks.iter().any(|deck| deck.id == "mk2-1"));
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }

    #[test]
    fn ipc_recording_lifecycle_saves_wav_and_flac_and_imports_to_library() {
        let dir = std::env::temp_dir().join(format!("deckpad-ipc-rec-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let library_path = dir.join("library.json");
        let wav_path = dir.join("captured.wav");
        let flac_path = dir.join("captured.flac");

        let mut state = DaemonState::default();
        state.library_path = Some(library_path.clone());

        // Initially idle
        let DaemonResponse::RecordingStatus(idle) =
            dispatch_ipc(&mut state, DaemonCommand::GetRecordingStatus)
        else {
            panic!("expected RecordingStatus");
        };
        assert!(!idle.is_recording);
        assert_eq!(idle.source, None);
        assert_eq!(idle.position_ms, 0);
        assert_eq!(idle.peak_linear, 0.0);

        // Start recording Both (mic + speakers) in WAV format
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::StartRecording {
                    source: IpcRecordingSource::Both,
                    format: Some(IpcRecordingFormat::Wav),
                },
            ),
            DaemonResponse::Ok
        );

        // Starting again while active returns an error
        assert!(matches!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::StartRecording {
                    source: IpcRecordingSource::Microphone,
                    format: None,
                },
            ),
            DaemonResponse::Error(_)
        ));

        // Feed 200 ms of mic + speakers synthetic PCM
        let frames = 9_600usize; // 200 ms at 48 kHz
        state
            .recorder
            .push_mic_pcm(&vec![0.3f32; frames * 2], 48_000, 2)
            .unwrap();
        state
            .recorder
            .push_speaker_pcm(&vec![0.4f32; frames * 2], 48_000, 2)
            .unwrap();

        let DaemonResponse::RecordingStatus(active) =
            dispatch_ipc(&mut state, DaemonCommand::GetRecordingStatus)
        else {
            panic!("expected active RecordingStatus");
        };
        assert!(active.is_recording);
        assert_eq!(active.source, Some(IpcRecordingSource::Both));
        assert_eq!(active.position_ms, 200);
        assert!((active.peak_linear - 0.4).abs() < 0.01);

        // Stop, save as WAV, and import into library
        let DaemonResponse::RecordingStopped {
            path,
            duration_ms,
            sound_id,
        } = dispatch_ipc(
            &mut state,
            DaemonCommand::StopRecording {
                output_path: Some(wav_path.clone()),
                format: Some(IpcRecordingFormat::Wav),
                import_to_library: true,
                title: Some("Mixed Clip".into()),
            },
        )
        else {
            panic!("expected RecordingStopped");
        };
        assert_eq!(path.as_deref(), Some(wav_path.as_path()));
        assert_eq!(duration_ms, 200);
        let imported_id = sound_id.expect("should return imported sound_id");
        assert!(wav_path.is_file());
        assert_eq!(state.sounds.len(), 1);
        assert_eq!(state.sounds[0].id, imported_id);
        assert_eq!(state.sounds[0].title, "Mixed Clip");
        assert_eq!(state.sounds[0].duration_ms, Some(200));
        let persisted = SoundLibrary::load_json(&library_path).unwrap();
        assert_eq!(persisted.sounds.len(), 1);
        assert_eq!(persisted.sounds[0].id, imported_id);

        // Record a second clip as FLAC without library import
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::StartRecording {
                    source: IpcRecordingSource::Speakers,
                    format: Some(IpcRecordingFormat::Flac),
                },
            ),
            DaemonResponse::Ok
        );
        state
            .recorder
            .push_speaker_pcm(&vec![0.25f32; 4_800 * 2], 48_000, 2)
            .unwrap();
        let DaemonResponse::RecordingStopped {
            path,
            duration_ms,
            sound_id,
        } = dispatch_ipc(
            &mut state,
            DaemonCommand::StopRecording {
                output_path: Some(flac_path.clone()),
                format: None, // inferred from .flac extension
                import_to_library: false,
                title: None,
            },
        )
        else {
            panic!("expected RecordingStopped for FLAC");
        };
        assert_eq!(path.as_deref(), Some(flac_path.as_path()));
        assert_eq!(duration_ms, 100);
        assert_eq!(sound_id, None);
        let flac_bytes = fs::read(&flac_path).unwrap();
        assert!(flac_bytes.starts_with(b"fLaC"));
        assert_eq!(state.sounds.len(), 1);

        // Last recorded path is reflected in idle status
        let DaemonResponse::RecordingStatus(after) =
            dispatch_ipc(&mut state, DaemonCommand::GetRecordingStatus)
        else {
            panic!("expected RecordingStatus after stop");
        };
        assert!(!after.is_recording);
        assert_eq!(after.last_recorded_path.as_deref(), Some(flac_path.as_path()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plugin_ipc_commands_dispatch_through_mock_runtime() {
        use crate::plugin_bridge::MockPluginRuntime;
        use deckpad_core::ipc::{IpcPluginAction, IpcPluginInfo, IpcPluginKeyState};

        let existing = IpcPluginInfo {
            id: "com.example.counter".into(),
            name: "Counter".into(),
            author: "Example".into(),
            version: "1.2.0".into(),
            description: "Counter plugin".into(),
            category: Some("Utilities".into()),
            path: PathBuf::from("/plugins/com.example.counter.sdPlugin"),
            sdk_version: 2,
            running: false,
            encrypted: false,
            error: None,
            actions: vec![IpcPluginAction {
                uuid: "com.example.counter.increment".into(),
                name: "Increment".into(),
                tooltip: Some("Add 1".into()),
                icon_path: None,
                controllers: vec!["Keypad".into()],
                supported_in_multi_actions: true,
            }],
        };

        let mock = MockPluginRuntime::with_plugins(vec![existing.clone()]);
        mock.set_key_states(vec![IpcPluginKeyState {
            context: "deck-1:0:0".into(),
            title: Some("42".into()),
            state: Some(1),
            alert: false,
            ok: true,
        }]);

        let mut state = DaemonState::default();
        state.set_plugin_runtime(Box::new(mock.clone()));

        // 1. ListPlugins
        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::ListPlugins),
            DaemonResponse::Plugins(vec![existing.clone()])
        );

        // 2. RescanPlugins
        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::RescanPlugins),
            DaemonResponse::Plugins(vec![existing.clone()])
        );
        assert_eq!(mock.rescan_count(), 1);

        // 3. InstallPlugin
        let install_path = PathBuf::from("/tmp/com.example.timer.streamDeckPlugin");
        let DaemonResponse::PluginInstalled(installed) = dispatch_ipc(
            &mut state,
            DaemonCommand::InstallPlugin {
                source_path: install_path.clone(),
            },
        ) else {
            panic!("expected PluginInstalled");
        };
        assert_eq!(installed.id, "com.example.timer");
        assert_eq!(mock.installed_sources(), vec![install_path]);

        // 4. StartPlugin
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::StartPlugin {
                    plugin_id: "com.example.counter".into(),
                },
            ),
            DaemonResponse::Ok
        );
        let DaemonResponse::Plugins(after_start) =
            dispatch_ipc(&mut state, DaemonCommand::ListPlugins)
        else {
            panic!("expected Plugins");
        };
        assert!(
            after_start
                .iter()
                .find(|p| p.id == "com.example.counter")
                .unwrap()
                .running
        );
        assert!(matches!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::StartPlugin {
                    plugin_id: "missing.plugin".into(),
                },
            ),
            DaemonResponse::Error(_)
        ));

        // 5. StopPlugin
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::StopPlugin {
                    plugin_id: "com.example.counter".into(),
                },
            ),
            DaemonResponse::Ok
        );
        let DaemonResponse::Plugins(after_stop) =
            dispatch_ipc(&mut state, DaemonCommand::ListPlugins)
        else {
            panic!("expected Plugins");
        };
        assert!(
            !after_stop
                .iter()
                .find(|p| p.id == "com.example.counter")
                .unwrap()
                .running
        );

        // 6. TriggerPluginAction
        assert_eq!(
            dispatch_ipc(
                &mut state,
                DaemonCommand::TriggerPluginAction {
                    action_uuid: "com.example.counter.increment".into(),
                    context: "deck-1:0:0".into(),
                    settings: serde_json::json!({ "step": 2 }),
                    is_key_up: true,
                },
            ),
            DaemonResponse::Ok
        );
        let triggered = mock.triggered_actions();
        assert_eq!(triggered.len(), 1);
        assert_eq!(triggered[0].action_uuid, "com.example.counter.increment");
        assert_eq!(triggered[0].context, "deck-1:0:0");
        assert_eq!(triggered[0].settings, serde_json::json!({ "step": 2 }));
        assert!(triggered[0].is_key_up);

        // 7. GetPluginKeyStates
        assert_eq!(
            dispatch_ipc(&mut state, DaemonCommand::GetPluginKeyStates),
            DaemonResponse::PluginKeyStates(vec![IpcPluginKeyState {
                context: "deck-1:0:0".into(),
                title: Some("42".into()),
                state: Some(1),
                alert: false,
                ok: true,
            }])
        );
    }
}
