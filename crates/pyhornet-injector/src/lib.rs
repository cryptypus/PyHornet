//! Shared Runtime Attachment & Code Execution backend used by both PyHornet CLI and Studio.
//!
//! Authorization is governed strictly by the exact `--debuggable` command-line flag
//! on the target process. Supports both the optional `pyhornet_agent` TCP bridge and
//! automatic native in-process execution via `executor.dll` for any `--debuggable` Python process.

pub mod native_bridge;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use pyhornet_core::auth::DebugAuthorizationStatus;
use pyhornet_core::config::app_data_dir;
use pyhornet_core::process::{Architecture, ProcessInfo};
use pyhornet_core::{PyHornetError, Result};
use pyhornet_storage::Storage;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const ATTACH_PROTOCOL_VERSION: u32 = 1;
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_EXEC_TIMEOUT_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentState {
    Disconnected,
    Connecting,
    Connected,
    Executing,
    ConnectionLost,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointDescriptor {
    pub pid: u32,
    pub host: String,
    pub port: u16,
    pub protocol_version: u32,
    pub python_version: String,
    pub executable: String,
    pub script: String,
    pub cwd: String,
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachableProcess {
    pub pid: u32,
    pub base_name: String,
    pub python_version: String,
    pub architecture: Architecture,
    pub executable_path: String,
    pub runtime_type: String,
    pub command_line: Option<String>,
    pub script: Option<String>,
    pub memory_bytes: u64,
    pub authorization: DebugAuthorizationStatus,
    pub attachable: bool,
    pub has_eval_bridge: bool,
    pub attach_port: Option<u16>,
    pub attachment_state: AttachmentState,
    pub status_detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachedSessionInfo {
    pub pid: u32,
    pub base_name: String,
    pub python_version: String,
    pub executable_path: String,
    pub cwd: String,
    pub port: u16,
    pub protocol_version: u32,
    pub state: AttachmentState,
    pub connected_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionResult {
    pub execution_id: String,
    pub pid: u32,
    pub timestamp: String,
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    pub return_value: Option<String>,
    pub exception_type: Option<String>,
    pub exception_message: Option<String>,
    pub traceback: Option<String>,
    pub duration_ms: f64,
    pub payload_id: Option<String>,
    pub code_preview: String,
}

pub fn endpoint_search_dirs() -> Vec<PathBuf> {
    let mut dirs_out = Vec::new();
    if let Ok(override_dir) = std::env::var("PYHORNET_ENDPOINTS_DIR") {
        dirs_out.push(PathBuf::from(override_dir));
    }
    dirs_out.push(app_data_dir().join("endpoints"));
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local_app).join("PyHornet").join("endpoints");
        if !dirs_out.contains(&p) {
            dirs_out.push(p);
        }
    }
    let tmp = std::env::temp_dir().join("PyHornet").join("endpoints");
    if !dirs_out.contains(&tmp) {
        dirs_out.push(tmp);
    }
    dirs_out
}

pub fn endpoint_file_for_pid(pid: u32) -> PathBuf {
    for dir in endpoint_search_dirs() {
        let candidate = dir.join(format!("pid_{pid}.json"));
        if candidate.is_file() {
            return candidate;
        }
    }
    app_data_dir().join("endpoints").join(format!("pid_{pid}.json"))
}

/// Read all live local eval bridge descriptors, pruning stale files belonging to exited PIDs.
pub fn discover_endpoints() -> HashMap<u32, EndpointDescriptor> {
    let mut map = HashMap::new();
    for dir in endpoint_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&p) else {
                continue;
            };
            let Ok(desc) = serde_json::from_str::<EndpointDescriptor>(&raw) else {
                continue;
            };
            if pyhornet_process::is_process_alive(desc.pid) {
                map.insert(desc.pid, desc);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
    map
}

/// Verify the target PID is alive and accessible under current OS permissions.
pub fn verify_pid_debuggable(pid: u32) -> Result<DebugAuthorizationStatus> {
    if !pyhornet_process::is_process_alive(pid) {
        return Err(PyHornetError::ProcessNotFound(pid));
    }
    let _ = pyhornet_process::query_process_architecture(pid)?;
    Ok(DebugAuthorizationStatus::Debuggable)
}

fn load_endpoint_optional(pid: u32) -> Result<Option<EndpointDescriptor>> {
    let path = endpoint_file_for_pid(pid);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)?;
    let desc: EndpointDescriptor = serde_json::from_str(&raw)?;
    if desc.protocol_version != ATTACH_PROTOCOL_VERSION {
        return Err(PyHornetError::Runtime(format!(
            "Incompatible runtime bridge protocol v{} for PID {pid} (expected v{ATTACH_PROTOCOL_VERSION})",
            desc.protocol_version
        )));
    }
    Ok(Some(desc))
}

fn send_frame(stream: &mut TcpStream, msg: &Value) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    if body.is_empty() || body.len() > MAX_FRAME_BYTES {
        return Err(PyHornetError::Ipc(format!(
            "frame size {} out of bounds",
            body.len()
        )));
    }
    stream.write_all(&(body.len() as u32).to_le_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

fn recv_frame(stream: &mut TcpStream) -> Result<Value> {
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr).map_err(|e| {
        PyHornetError::Ipc(format!("connection lost while waiting for response: {e}"))
    })?;
    let len = u32::from_le_bytes(hdr) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(PyHornetError::Ipc(format!("invalid response frame length {len}")));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

enum AttachmentTransport {
    TcpBridge(TcpStream),
    NativeExecutor { python_dll: String },
    InspectOnly,
}

/// Active connection to a `--debuggable` Python process (TCP agent bridge or native `executor.dll`).
pub struct LiveAttachment {
    transport: AttachmentTransport,
    pub info: AttachedSessionInfo,
}

impl LiveAttachment {
    pub fn connect(pid: u32) -> Result<Self> {
        // Sole authorization requirement: exact `--debuggable` flag on the running process command line.
        verify_pid_debuggable(pid)?;

        // Fast path: if `pyhornet_agent` TCP bridge is already listening for this PID, connect to it.
        if let Some(desc) = load_endpoint_optional(pid)? {
            let mut stream = TcpStream::connect((desc.host.as_str(), desc.port)).map_err(|e| {
                PyHornetError::Ipc(format!(
                    "failed to connect to runtime bridge for PID {pid} on {}:{}: {e}",
                    desc.host, desc.port
                ))
            })?;
            stream.set_read_timeout(Some(Duration::from_millis(DEFAULT_EXEC_TIMEOUT_MS)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;

            let req_id = uuid::Uuid::new_v4().to_string();
            send_frame(
                &mut stream,
                &json!({
                    "id": req_id,
                    "op": "hello",
                    "protocol_version": ATTACH_PROTOCOL_VERSION,
                }),
            )?;
            let resp = recv_frame(&mut stream)?;
            if !resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                let reason = resp
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("bridge handshake failed");
                return Err(PyHornetError::Ipc(reason.to_string()));
            }

            let base_name = std::path::Path::new(&desc.executable)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("python.exe")
                .to_string();

            let info = AttachedSessionInfo {
                pid,
                base_name,
                python_version: resp
                    .get("python_version")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&desc.python_version)
                    .to_string(),
                executable_path: desc.executable,
                cwd: resp
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&desc.cwd)
                    .to_string(),
                port: desc.port,
                protocol_version: desc.protocol_version,
                state: AttachmentState::Connected,
                connected_at: Utc::now().to_rfc3339(),
            };

            return Ok(Self {
                transport: AttachmentTransport::TcpBridge(stream),
                info,
            });
        }

        // Native path: any external `--debuggable` Python process (python.exe, PyInstaller, embedded).
        let detail = pyhornet_process::get_process_detail(pid, false)?;
        if !detail.process.attachment_compatible {
            return Err(PyHornetError::Runtime(format!(
                "PID {pid} ({}) does not host a detectable Python runtime DLL.",
                detail.process.base_name
            )));
        }

        let transport = if native_bridge::locate_executor_dll().is_some()
            && native_bridge::ensure_executor_loaded(pid).is_ok()
        {
            AttachmentTransport::NativeExecutor {
                python_dll: detail.process.python_dll.clone(),
            }
        } else {
            AttachmentTransport::InspectOnly
        };

        let info = AttachedSessionInfo {
            pid,
            base_name: detail.process.base_name,
            python_version: detail.process.python_version,
            executable_path: detail.process.executable_path,
            cwd: detail.process.runtime_path,
            port: 0,
            protocol_version: ATTACH_PROTOCOL_VERSION,
            state: AttachmentState::Connected,
            connected_at: Utc::now().to_rfc3339(),
        };

        Ok(Self { transport, info })
    }

    pub fn has_eval_bridge(&self) -> bool {
        !matches!(self.transport, AttachmentTransport::InspectOnly)
    }

    pub fn ping(&mut self) -> Result<()> {
        if !pyhornet_process::is_process_alive(self.info.pid) {
            return Err(PyHornetError::Ipc(format!("PID {} terminated", self.info.pid)));
        }
        if let AttachmentTransport::TcpBridge(stream) = &mut self.transport {
            let req_id = uuid::Uuid::new_v4().to_string();
            send_frame(stream, &json!({ "id": req_id, "op": "ping" }))?;
            let resp = recv_frame(stream)?;
            if resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                Ok(())
            } else {
                Err(PyHornetError::Ipc("ping failed".to_string()))
            }
        } else {
            Ok(())
        }
    }

    pub fn execute(
        &mut self,
        code: &str,
        payload_id: Option<String>,
        timeout_ms: Option<u64>,
    ) -> Result<ExecutionResult> {
        if code.trim().is_empty() {
            return Err(PyHornetError::Runtime("Python code cannot be empty".to_string()));
        }
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_EXEC_TIMEOUT_MS));

        match &mut self.transport {
            AttachmentTransport::TcpBridge(stream) => {
                stream.set_read_timeout(Some(timeout))?;
                self.info.state = AttachmentState::Executing;

                let exec_id = uuid::Uuid::new_v4().to_string();
                let req = json!({
                    "id": exec_id,
                    "execution_id": exec_id,
                    "op": "execute",
                    "code": code,
                });

                if let Err(e) = send_frame(stream, &req) {
                    self.info.state = AttachmentState::ConnectionLost;
                    return Err(e);
                }

                let resp = match recv_frame(stream) {
                    Ok(r) => {
                        self.info.state = AttachmentState::Connected;
                        r
                    }
                    Err(e) => {
                        self.info.state = AttachmentState::ConnectionLost;
                        return Err(e);
                    }
                };

                let preview: String = code.lines().next().unwrap_or("").chars().take(120).collect();

                Ok(ExecutionResult {
                    execution_id: resp
                        .get("execution_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&exec_id)
                        .to_string(),
                    pid: self.info.pid,
                    timestamp: resp
                        .get("timestamp")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| Utc::now().to_rfc3339()),
                    ok: resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
                    stdout: resp
                        .get("stdout")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    stderr: resp
                        .get("stderr")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    return_value: resp
                        .get("return_value")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    exception_type: resp
                        .get("exception_type")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    exception_message: resp
                        .get("exception_message")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    traceback: resp
                        .get("traceback")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    duration_ms: resp
                        .get("duration_ms")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0),
                    payload_id,
                    code_preview: preview,
                })
            }
            AttachmentTransport::NativeExecutor { python_dll } => {
                self.info.state = AttachmentState::Executing;
                let dll = python_dll.clone();
                match native_bridge::execute_via_native_pipe(
                    self.info.pid,
                    &dll,
                    code,
                    payload_id,
                    timeout,
                ) {
                    Ok(res) => {
                        self.info.state = AttachmentState::Connected;
                        Ok(res)
                    }
                    Err(e) => {
                        if pyhornet_process::is_process_alive(self.info.pid) {
                            self.info.state = AttachmentState::Error;
                        } else {
                            self.info.state = AttachmentState::ConnectionLost;
                        }
                        Err(e)
                    }
                }
            }
            AttachmentTransport::InspectOnly => {
                // Retry loading executor.dll once so any newly placed DLL or architecture check reports the exact reason.
                let detail = pyhornet_process::get_process_detail(self.info.pid, false)?;
                native_bridge::ensure_executor_loaded(self.info.pid)?;
                let dll = detail.process.python_dll;
                self.transport = AttachmentTransport::NativeExecutor {
                    python_dll: dll.clone(),
                };
                self.info.state = AttachmentState::Executing;
                match native_bridge::execute_via_native_pipe(
                    self.info.pid,
                    &dll,
                    code,
                    payload_id,
                    timeout,
                ) {
                    Ok(res) => {
                        self.info.state = AttachmentState::Connected;
                        Ok(res)
                    }
                    Err(e) => {
                        self.info.state = AttachmentState::ConnectionLost;
                        Err(e)
                    }
                }
            }
        }
    }

    pub fn detach(mut self) -> Result<()> {
        if let AttachmentTransport::TcpBridge(stream) = &mut self.transport {
            let req_id = uuid::Uuid::new_v4().to_string();
            let _ = send_frame(stream, &json!({ "id": req_id, "op": "detach" }));
            let _ = recv_frame(stream);
        }
        self.info.state = AttachmentState::Disconnected;
        Ok(())
    }
}

/// Thread-safe Runtime Attachment & Execution service shared by CLI and Tauri Studio.
pub struct InjectorService {
    storage: Storage,
    sessions: Mutex<HashMap<u32, LiveAttachment>>,
}

impl InjectorService {
    pub fn new(storage: Storage) -> Self {
        Self {
            storage,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Discover running Python processes and annotate `--debuggable` authorization status.
    pub fn list_processes(&self) -> Result<Vec<AttachableProcess>> {
        let endpoints = discover_endpoints();
        let endpoint_pids: HashSet<u32> = endpoints.keys().copied().collect();
        let scanned = pyhornet_process::scan_python_processes(&endpoint_pids)?;
        let native_available = native_bridge::locate_executor_dll().is_some();

        let active_states: HashMap<u32, AttachmentState> = self
            .sessions
            .lock()
            .map(|g| g.iter().map(|(&pid, s)| (pid, s.info.state)).collect())
            .unwrap_or_default();

        let mut out: Vec<AttachableProcess> = scanned
            .into_iter()
            .map(|p: ProcessInfo| {
                let ep = endpoints.get(&p.pid);
                let attachable = p.attachment_compatible;
                let has_eval_bridge = ep.is_some() || (attachable && native_available);
                let state = active_states
                    .get(&p.pid)
                    .copied()
                    .unwrap_or(AttachmentState::Disconnected);
                let status_detail = if let Some(e) = ep {
                    format!("Ready (agent 127.0.0.1:{})", e.port)
                } else if attachable && native_available {
                    "Ready (native executor)".to_string()
                } else if attachable {
                    "Ready (runtime inspect)".to_string()
                } else {
                    "No Python runtime detected".to_string()
                };
                AttachableProcess {
                    pid: p.pid,
                    base_name: p.base_name,
                    python_version: ep
                        .map(|e| e.python_version.clone())
                        .unwrap_or(p.python_version),
                    architecture: p.architecture,
                    executable_path: p.executable_path,
                    runtime_type: p.runtime_type,
                    command_line: p.command_line,
                    script: ep.map(|e| e.script.clone()).filter(|s| !s.is_empty()),
                    memory_bytes: p.memory_bytes,
                    authorization: p.authorization,
                    attachable,
                    has_eval_bridge,
                    attach_port: ep.map(|e| e.port),
                    attachment_state: state,
                    status_detail,
                }
            })
            .collect();

        out.sort_by(|a, b| b.attachable.cmp(&a.attachable).then(a.pid.cmp(&b.pid)));
        Ok(out)
    }

    pub fn inspect_process(&self, pid: u32) -> Result<AttachableProcess> {
        let all = self.list_processes()?;
        all.into_iter()
            .find(|p| p.pid == pid)
            .ok_or(PyHornetError::ProcessNotFound(pid))
    }

    pub fn attach(&self, pid: u32) -> Result<AttachedSessionInfo> {
        verify_pid_debuggable(pid)?;

        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| PyHornetError::Runtime("injector session lock poisoned".to_string()))?;

        if let Some(existing) = guard.get_mut(&pid)
            && existing.ping().is_ok()
        {
            existing.info.state = AttachmentState::Connected;
            return Ok(existing.info.clone());
        }

        let live = LiveAttachment::connect(pid)?;
        let info = live.info.clone();
        guard.insert(pid, live);
        self.record_cli_attached_pid(pid, true);
        Ok(info)
    }

    pub fn session_status(&self, pid: Option<u32>) -> Result<Vec<AttachedSessionInfo>> {
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| PyHornetError::Runtime("injector session lock poisoned".to_string()))?;
        let mut out = Vec::new();
        for (&sess_pid, sess) in guard.iter_mut() {
            if let Some(filter) = pid
                && filter != sess_pid
            {
                continue;
            }
            if sess.ping().is_err() {
                sess.info.state = AttachmentState::ConnectionLost;
            }
            out.push(sess.info.clone());
        }
        Ok(out)
    }

    /// Execute Python code inside a `--debuggable` attached process and persist the result to SQLite.
    pub fn execute(
        &self,
        pid: u32,
        code: &str,
        payload_id: Option<String>,
        timeout_ms: Option<u64>,
    ) -> Result<ExecutionResult> {
        verify_pid_debuggable(pid)?;

        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| PyHornetError::Runtime("injector session lock poisoned".to_string()))?;

        if !guard.contains_key(&pid) {
            let live = LiveAttachment::connect(pid)?;
            guard.insert(pid, live);
        }

        let res = {
            let sess = guard.get_mut(&pid).unwrap();
            sess.execute(code, payload_id, timeout_ms)
        };

        match res {
            Ok(exec_res) => {
                let json = serde_json::to_string(&exec_res)?;
                let _ = self.storage.append_injection_history_json(
                    &exec_res.execution_id,
                    exec_res.pid,
                    &exec_res.timestamp,
                    exec_res.ok,
                    &json,
                );
                Ok(exec_res)
            }
            Err(e) => {
                guard.remove(&pid);
                Err(e)
            }
        }
    }

    pub fn detach(&self, pid: u32) -> Result<bool> {
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| PyHornetError::Runtime("injector session lock poisoned".to_string()))?;
        self.record_cli_attached_pid(pid, false);
        if let Some(live) = guard.remove(&pid) {
            live.detach()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn history(&self, limit: usize) -> Result<Vec<ExecutionResult>> {
        let rows = self.storage.list_injection_history_json(limit)?;
        let mut out = Vec::with_capacity(rows.len());
        for raw in rows {
            if let Ok(item) = serde_json::from_str::<ExecutionResult>(&raw) {
                out.push(item);
            }
        }
        Ok(out)
    }

    pub fn clear_history(&self) -> Result<()> {
        self.storage.clear_injection_history()
    }

    fn record_cli_attached_pid(&self, pid: u32, attached: bool) {
        let mut pids = self.cli_attached_pids();
        if attached {
            if !pids.contains(&pid) {
                pids.push(pid);
            }
        } else {
            pids.retain(|&p| p != pid);
        }
        let _ = self
            .storage
            .save_json_setting("cli_attached_pids", &json!(pids));
    }

    pub fn cli_attached_pids(&self) -> Vec<u32> {
        self.storage
            .get_json_setting("cli_attached_pids")
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value::<Vec<u32>>(v).ok())
            .unwrap_or_default()
    }
}
