#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use pyhornet_core::auth::{
    launch_args_authorization, parse_windows_command_line, DebugAuthorizationStatus,
    DEBUGGABLE_FLAG,
};
use pyhornet_core::config::{default_database_path, AppSettings};
use pyhornet_core::debugger::{
    BreakpointSpec, DebugLaunchConfig, DebugMode, DebugSessionInfo, DebugSessionSnapshot,
    EvaluateResult, InstrumentationLevel, SavedDebugTarget, StackFrameInfo, TargetInspectionReport,
    VariableModificationResult, VariableNode,
};
use pyhornet_core::events::RuntimeEvent;
use pyhornet_core::plugin::PluginManifest;
use pyhornet_core::process::{ProcessDetail, ProcessInfo};
use pyhornet_core::profiler::{ProfileDiff, ProfileSession};
use pyhornet_core::project::{
    ProjectAnalysis, ProjectDebugConfig, ProjectProfileConfig, ProjectRecord,
};
use pyhornet_core::runtime::{PythonRuntimeInfo, RuntimeConfig};
use pyhornet_core::scanner::FileDetectionReport;
use pyhornet_core::script::{ScriptEntry, ScriptExecutionResult};
use pyhornet_core::workflow::{WorkflowDefinition, WorkflowExecutionRecord};
use pyhornet_debugger::DebugService;
use pyhornet_injector::{
    AttachableProcess, AttachedSessionInfo, ExecutionResult, InjectorService,
};
use pyhornet_payloads::{code_may_modify_state, PayloadDefinition, PayloadStore};
use pyhornet_storage::Storage;
use serde::Deserialize;
use tauri::State;

struct AppState {
    storage: Storage,
    injector: Arc<InjectorService>,
    debugger: Arc<DebugService>,
}

#[derive(Debug, Deserialize)]
struct BpInput {
    line: u32,
    condition: Option<String>,
}

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
fn scan_processes(state: State<'_, AppState>) -> Result<Vec<ProcessInfo>, String> {
    state.debugger.list_processes().map_err(err_str)
}

#[tauri::command]
fn get_process_detail(pid: u32, state: State<'_, AppState>) -> Result<ProcessDetail, String> {
    state.debugger.inspect_process(pid).map_err(err_str)
}

#[tauri::command]
fn analyze_file(path: String) -> Result<FileDetectionReport, String> {
    pyhornet_scanner::analyze_file(&PathBuf::from(path)).map_err(err_str)
}

#[tauri::command]
fn list_projects(state: State<'_, AppState>) -> Result<Vec<ProjectRecord>, String> {
    state.storage.list_projects().map_err(err_str)
}

#[tauri::command]
fn register_project(
    directory: String,
    name: Option<String>,
    state: State<'_, AppState>,
) -> Result<ProjectRecord, String> {
    let dir_path = PathBuf::from(&directory);
    let analysis = pyhornet_projects::analyze_project(&dir_path).map_err(err_str)?;
    let derived_name = name.unwrap_or_else(|| {
        dir_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("python-project")
            .to_string()
    });
    let now = Utc::now().to_rfc3339();
    let rec = ProjectRecord {
        id: uuid::Uuid::new_v4().to_string(),
        name: derived_name,
        directory,
        interpreter_path: pyhornet_runtime::discover_runtimes(&[])
            .into_iter()
            .next()
            .map(|r| r.executable_path),
        venv_path: analysis.virtual_envs.first().cloned(),
        entry_point: analysis.entry_points.first().cloned(),
        frameworks: analysis.frameworks,
        dependencies: analysis.dependencies,
        env_vars: BTreeMap::new(),
        launch_args: Vec::new(),
        debug_config: ProjectDebugConfig::default(),
        profile_config: ProjectProfileConfig::default(),
        workflow_ids: Vec::new(),
        created_at: now.clone(),
        updated_at: now,
    };
    state.storage.upsert_project(&rec).map_err(err_str)?;
    Ok(rec)
}

#[tauri::command]
fn delete_project(id: String, state: State<'_, AppState>) -> Result<bool, String> {
    state.storage.delete_project(&id).map_err(err_str)
}

#[tauri::command]
fn analyze_project(directory: String) -> Result<ProjectAnalysis, String> {
    pyhornet_projects::analyze_project(&PathBuf::from(directory)).map_err(err_str)
}

#[tauri::command]
fn discover_runtimes() -> Vec<PythonRuntimeInfo> {
    pyhornet_runtime::discover_runtimes(&[])
}

#[tauri::command]
fn list_runtime_configs(state: State<'_, AppState>) -> Result<Vec<RuntimeConfig>, String> {
    state.storage.list_runtime_configs().map_err(err_str)
}

#[tauri::command]
fn save_runtime_config(config: RuntimeConfig, state: State<'_, AppState>) -> Result<(), String> {
    state.storage.save_runtime_config(&config).map_err(err_str)
}

#[tauri::command]
fn delete_runtime_config(id: String, state: State<'_, AppState>) -> Result<bool, String> {
    state.storage.delete_runtime_config(&id).map_err(err_str)
}

// ---- Unified Debugging & Executable Launch / Runtime Attachment ----

#[tauri::command]
fn debug_inspect_target(
    path: String,
    state: State<'_, AppState>,
) -> Result<TargetInspectionReport, String> {
    state
        .debugger
        .inspect_target(&PathBuf::from(path))
        .map_err(err_str)
}

#[tauri::command]
async fn debug_launch(
    config: DebugLaunchConfig,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || dbg.launch(config).map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn debug_attach_process(
    pid: u32,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || dbg.attach(pid).map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn debug_list_processes(state: State<'_, AppState>) -> Result<Vec<ProcessInfo>, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || dbg.list_processes().map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
fn debug_list_sessions(state: State<'_, AppState>) -> Result<Vec<DebugSessionInfo>, String> {
    state.debugger.list_sessions().map_err(err_str)
}

#[tauri::command]
async fn debug_get_snapshot(
    session_id: Option<String>,
    output_since: Option<usize>,
    include_process_detail: Option<bool>,
    state: State<'_, AppState>,
) -> Result<DebugSessionSnapshot, String> {
    let dbg = Arc::clone(&state.debugger);
    let since = output_since.unwrap_or(0);
    let include_pd = include_process_detail.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.get_snapshot_incremental(session_id.as_deref(), since, include_pd)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_set_breakpoints(
    session_id: Option<String>,
    file: String,
    breakpoints: Vec<BreakpointSpec>,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.set_breakpoints(session_id.as_deref(), &PathBuf::from(file), &breakpoints)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_detach_session(
    session_id: Option<String>,
    pid: Option<u32>,
    terminate: bool,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.stop_or_detach(session_id.as_deref(), pid, terminate)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
fn debug_parse_args(raw: String) -> Vec<String> {
    parse_windows_command_line(&raw)
}

#[tauri::command]
fn debug_check_launch_auth(args: Vec<String>) -> DebugAuthorizationStatus {
    launch_args_authorization(&args)
}

#[tauri::command]
fn debug_list_saved_targets(state: State<'_, AppState>) -> Result<Vec<SavedDebugTarget>, String> {
    state.debugger.list_saved_targets().map_err(err_str)
}

#[tauri::command]
fn debug_save_target(
    target: SavedDebugTarget,
    state: State<'_, AppState>,
) -> Result<SavedDebugTarget, String> {
    state.debugger.save_target(target).map_err(err_str)
}

#[tauri::command]
fn debug_delete_saved_target(id: String, state: State<'_, AppState>) -> Result<bool, String> {
    state.debugger.delete_saved_target(&id).map_err(err_str)
}

#[tauri::command]
fn debug_start(
    script_path: String,
    interpreter_path: String,
    instrumentation: String,
    stop_on_entry: bool,
    breakpoints: Vec<BpInput>,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let level = match instrumentation.as_str() {
        "basic" => InstrumentationLevel::Basic,
        "detailed" => InstrumentationLevel::Detailed,
        "deep" => InstrumentationLevel::Deep,
        _ => InstrumentationLevel::Standard,
    };
    let specs: Vec<BreakpointSpec> = breakpoints
        .into_iter()
        .map(|b| BreakpointSpec {
            file: script_path.clone(),
            line: b.line,
            condition: b.condition,
            hit_condition: None,
            log_message: None,
            enabled: true,
        })
        .collect();
    let cfg = DebugLaunchConfig {
        target_path: script_path,
        args: vec![DEBUGGABLE_FLAG.to_string()],
        working_dir: None,
        env_vars: BTreeMap::new(),
        interpreter_path: Some(interpreter_path),
        mode: DebugMode::FullDap,
        instrumentation: level,
        stop_on_entry,
        break_on_exceptions: false,
        use_external_console: false,
        breakpoints: specs,
    };
    state.debugger.launch(cfg).map_err(err_str)
}

#[tauri::command]
async fn debug_stop(
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.stop_or_detach(session_id.as_deref(), None, true)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)??;
    Ok(())
}

#[tauri::command]
async fn debug_continue(
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.continue_execution(session_id.as_deref())
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_step_over(
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.step_over(session_id.as_deref()).map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_step_into(
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.step_into(session_id.as_deref()).map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_step_out(
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.step_out(session_id.as_deref()).map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_pause(
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<DebugSessionInfo, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || dbg.pause(session_id.as_deref()).map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn debug_get_stack(
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<StackFrameInfo>, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.stack_trace(session_id.as_deref()).map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_get_variables(
    frame_id: i64,
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<VariableNode>, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.variables_for_frame(session_id.as_deref(), frame_id)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_expand_variables(
    variables_reference: i64,
    scope: String,
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<VariableNode>, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.expand_variables(session_id.as_deref(), variables_reference, &scope)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_set_variable(
    variables_reference: i64,
    name: String,
    value_expr: String,
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<VariableModificationResult, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.set_variable(session_id.as_deref(), variables_reference, &name, &value_expr)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
async fn debug_evaluate(
    expression: String,
    frame_id: i64,
    session_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<EvaluateResult, String> {
    let dbg = Arc::clone(&state.debugger);
    tauri::async_runtime::spawn_blocking(move || {
        dbg.evaluate(session_id.as_deref(), &expression, frame_id)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
fn debug_read_source(path: String) -> Result<String, String> {
    fs::read_to_string(path).map_err(err_str)
}

// ---- Native Windows File & Directory Dialogs ----

#[tauri::command]
fn dialog_browse_debug_file() -> Result<Option<String>, String> {
    use std::mem::{size_of, zeroed};
    use std::ptr;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let filter: Vec<u16> = "Python & Executables (*.exe;*.py;*.pyw)\0*.exe;*.py;*.pyw\0Executables (*.exe)\0*.exe\0Python Scripts (*.py;*.pyw)\0*.py;*.pyw\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Select Executable or Python Script to Debug\0"
        .encode_utf16()
        .collect();
    let mut file_buf = vec![0u16; 4096];

    let mut ofn: OPENFILENAMEW = unsafe { zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = ptr::null_mut();
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return Ok(None);
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
    let path = String::from_utf16_lossy(&file_buf[..len]);
    if path.is_empty() {
        Ok(None)
    } else {
        Ok(Some(path))
    }
}

#[tauri::command]
fn dialog_browse_directory() -> Result<Option<String>, String> {
    use std::mem::zeroed;
    use std::ptr;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
        BROWSEINFOW,
    };

    let title: Vec<u16> = "Select Working Directory\0".encode_utf16().collect();
    let mut display_buf = [0u16; 260];
    let mut bi: BROWSEINFOW = unsafe { zeroed() };
    bi.hwndOwner = ptr::null_mut();
    bi.pszDisplayName = display_buf.as_mut_ptr();
    bi.lpszTitle = title.as_ptr();
    bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;

    let pidl = unsafe { SHBrowseForFolderW(&mut bi) };
    if pidl.is_null() {
        return Ok(None);
    }

    let mut path_buf = [0u16; 4096];
    let ok = unsafe { SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr()) };
    unsafe { CoTaskMemFree(pidl.cast()) };
    if ok == 0 {
        return Ok(None);
    }
    let len = path_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(path_buf.len());
    let path = String::from_utf16_lossy(&path_buf[..len]);
    if path.is_empty() {
        Ok(None)
    } else {
        Ok(Some(path))
    }
}

#[tauri::command]
fn run_profile(
    script_path: String,
    interpreter_path: String,
    state: State<'_, AppState>,
) -> Result<ProfileSession, String> {
    let agent_dir = pyhornet_debugger::locate_python_agent_dir()
        .ok_or_else(|| "Unable to locate PyHornet python-agent directory".to_string())?;
    let script = PathBuf::from(&script_path);
    let session = pyhornet_profiler::run_profile_session(
        &PathBuf::from(interpreter_path),
        &agent_dir,
        &script,
        script.parent(),
        &BTreeMap::new(),
    )
    .map_err(err_str)?;
    state.storage.save_profile_session(&session).map_err(err_str)?;
    Ok(session)
}

#[tauri::command]
fn list_profile_sessions(state: State<'_, AppState>) -> Result<Vec<ProfileSession>, String> {
    state.storage.list_profile_sessions().map_err(err_str)
}

#[tauri::command]
fn compare_profile_sessions(
    baseline_id: String,
    candidate_id: String,
    state: State<'_, AppState>,
) -> Result<ProfileDiff, String> {
    let sessions = state.storage.list_profile_sessions().map_err(err_str)?;
    let base = sessions
        .iter()
        .find(|s| s.id == baseline_id)
        .ok_or("Baseline session not found")?;
    let cand = sessions
        .iter()
        .find(|s| s.id == candidate_id)
        .ok_or("Candidate session not found")?;
    Ok(pyhornet_profiler::compare_sessions(base, cand))
}

#[tauri::command]
fn list_workflows(state: State<'_, AppState>) -> Result<Vec<WorkflowDefinition>, String> {
    let mut list = state.storage.list_workflows().map_err(err_str)?;
    if list.is_empty() {
        for tpl in pyhornet_workflows::default_templates() {
            let _ = state.storage.save_workflow(&tpl);
            list.push(tpl);
        }
    }
    Ok(list)
}

#[tauri::command]
fn save_workflow(workflow: WorkflowDefinition, state: State<'_, AppState>) -> Result<i64, String> {
    state.storage.save_workflow(&workflow).map_err(err_str)
}

#[tauri::command]
fn delete_workflow(id: String, state: State<'_, AppState>) -> Result<bool, String> {
    state.storage.delete_workflow(&id).map_err(err_str)
}

#[tauri::command]
async fn run_workflow(
    id: String,
    state: State<'_, AppState>,
) -> Result<WorkflowExecutionRecord, String> {
    let wf = state
        .storage
        .get_workflow(&id)
        .map_err(err_str)?
        .ok_or_else(|| format!("Workflow '{id}' not found"))?;
    let rec = pyhornet_workflows::execute_workflow(&wf)
        .await
        .map_err(err_str)?;
    state.storage.save_workflow_run(&rec).map_err(err_str)?;
    Ok(rec)
}

#[tauri::command]
fn list_workflow_runs(state: State<'_, AppState>) -> Result<Vec<WorkflowExecutionRecord>, String> {
    state.storage.list_workflow_runs(50).map_err(err_str)
}

#[tauri::command]
fn list_workflow_versions(
    workflow_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<(i64, String, WorkflowDefinition)>, String> {
    state
        .storage
        .list_workflow_versions(&workflow_id)
        .map_err(err_str)
}

#[tauri::command]
fn list_events(limit: usize, state: State<'_, AppState>) -> Result<Vec<RuntimeEvent>, String> {
    state.storage.list_events(limit).map_err(err_str)
}

#[tauri::command]
fn clear_events(state: State<'_, AppState>) -> Result<(), String> {
    state.storage.clear_events().map_err(err_str)
}

#[tauri::command]
fn list_scripts(state: State<'_, AppState>) -> Result<Vec<ScriptEntry>, String> {
    state.storage.list_scripts().map_err(err_str)
}

#[tauri::command]
fn save_script(script: ScriptEntry, state: State<'_, AppState>) -> Result<(), String> {
    state.storage.save_script(&script).map_err(err_str)
}

#[tauri::command]
fn delete_script(id: String, state: State<'_, AppState>) -> Result<bool, String> {
    state.storage.delete_script(&id).map_err(err_str)
}

#[tauri::command]
fn run_script(
    script_id: Option<String>,
    source: String,
    interpreter_path: String,
) -> Result<ScriptExecutionResult, String> {
    pyhornet_runtime::execute_script_source(
        &PathBuf::from(interpreter_path),
        script_id,
        &source,
        None,
        &BTreeMap::new(),
    )
    .map_err(err_str)
}

#[tauri::command]
fn list_plugins(state: State<'_, AppState>) -> Result<Vec<PluginManifest>, String> {
    state.storage.list_plugins().map_err(err_str)
}

#[tauri::command]
fn save_plugin(plugin: PluginManifest, state: State<'_, AppState>) -> Result<(), String> {
    state.storage.save_plugin(&plugin).map_err(err_str)
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Result<AppSettings, String> {
    state.storage.get_settings().map_err(err_str)
}

#[tauri::command]
fn save_settings(settings: AppSettings, state: State<'_, AppState>) -> Result<(), String> {
    state.storage.save_settings(&settings).map_err(err_str)
}

#[tauri::command]
fn get_ui_preferences(state: State<'_, AppState>) -> Result<Option<serde_json::Value>, String> {
    state
        .storage
        .get_json_setting("ui_preferences")
        .map_err(err_str)
}

#[tauri::command]
fn save_ui_preferences(
    prefs: serde_json::Value,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state
        .storage
        .save_json_setting("ui_preferences", &prefs)
        .map_err(err_str)
}

#[tauri::command]
async fn inject_list_processes(state: State<'_, AppState>) -> Result<Vec<AttachableProcess>, String> {
    let inj = Arc::clone(&state.injector);
    tauri::async_runtime::spawn_blocking(move || inj.list_processes().map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn inject_inspect_process(
    pid: u32,
    state: State<'_, AppState>,
) -> Result<AttachableProcess, String> {
    let inj = Arc::clone(&state.injector);
    tauri::async_runtime::spawn_blocking(move || inj.inspect_process(pid).map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn inject_attach(pid: u32, state: State<'_, AppState>) -> Result<AttachedSessionInfo, String> {
    let inj = Arc::clone(&state.injector);
    tauri::async_runtime::spawn_blocking(move || inj.attach(pid).map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn inject_detach(pid: u32, state: State<'_, AppState>) -> Result<bool, String> {
    let inj = Arc::clone(&state.injector);
    tauri::async_runtime::spawn_blocking(move || inj.detach(pid).map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn inject_status(
    pid: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<AttachedSessionInfo>, String> {
    let inj = Arc::clone(&state.injector);
    tauri::async_runtime::spawn_blocking(move || inj.session_status(pid).map_err(err_str))
        .await
        .map_err(err_str)?
}

#[tauri::command]
async fn inject_execute(
    pid: u32,
    code: String,
    payload_id: Option<String>,
    timeout_ms: Option<u64>,
    state: State<'_, AppState>,
) -> Result<ExecutionResult, String> {
    let inj = Arc::clone(&state.injector);
    tauri::async_runtime::spawn_blocking(move || {
        inj.execute(pid, &code, payload_id, timeout_ms)
            .map_err(err_str)
    })
    .await
    .map_err(err_str)?
}

#[tauri::command]
fn inject_history(limit: usize, state: State<'_, AppState>) -> Result<Vec<ExecutionResult>, String> {
    state.injector.history(limit).map_err(err_str)
}

#[tauri::command]
fn inject_clear_history(state: State<'_, AppState>) -> Result<(), String> {
    state.injector.clear_history().map_err(err_str)
}

#[tauri::command]
fn payloads_list(state: State<'_, AppState>) -> Result<Vec<PayloadDefinition>, String> {
    PayloadStore::new(&state.storage)
        .list_all()
        .map_err(err_str)
}

#[tauri::command]
fn payloads_save_custom(
    payload: PayloadDefinition,
    state: State<'_, AppState>,
) -> Result<PayloadDefinition, String> {
    PayloadStore::new(&state.storage)
        .save_custom(payload)
        .map_err(err_str)
}

#[tauri::command]
fn payloads_delete_custom(id: String, state: State<'_, AppState>) -> Result<bool, String> {
    PayloadStore::new(&state.storage)
        .delete_custom(&id)
        .map_err(err_str)
}

#[tauri::command]
fn payloads_check_modifies_state(code: String) -> bool {
    code_may_modify_state(&code)
}

/// RAII guard ensuring `CloseClipboard` is always called on every exit path.
struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::DataExchange::CloseClipboard();
        }
    }
}

#[tauri::command]
fn clipboard_write_text(text: String) -> Result<(), String> {
    use std::ptr;
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return Err("Failed to open Windows clipboard".to_string());
        }
        let _guard = ClipboardGuard;
        if EmptyClipboard() == 0 {
            return Err("Failed to empty Windows clipboard".to_string());
        }
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            return Err("Failed to allocate clipboard memory".to_string());
        }
        let locked = GlobalLock(hmem) as *mut u16;
        if locked.is_null() {
            GlobalFree(hmem);
            return Err("Failed to lock clipboard memory".to_string());
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), locked, wide.len());
        GlobalUnlock(hmem);

        if SetClipboardData(CF_UNICODETEXT as u32, hmem).is_null() {
            GlobalFree(hmem);
            return Err("Failed to set Windows clipboard text".to_string());
        }
    }
    Ok(())
}

#[tauri::command]
fn clipboard_read_text() -> Result<String, String> {
    use std::ptr;
    use windows_sys::Win32::System::DataExchange::{GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return Err("Failed to open Windows clipboard".to_string());
        }
        let _guard = ClipboardGuard;
        let handle = GetClipboardData(CF_UNICODETEXT as u32);
        if handle.is_null() {
            return Ok(String::new());
        }
        let locked = GlobalLock(handle) as *const u16;
        if locked.is_null() {
            return Ok(String::new());
        }
        let mut len = 0usize;
        while *locked.add(len) != 0 && len < 1_048_576 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(locked, len);
        let text = String::from_utf16_lossy(slice);
        GlobalUnlock(handle);
        Ok(text)
    }
}

fn main() {
    let storage = Storage::open(&default_database_path())
        .expect("failed to initialize PyHornet SQLite storage");
    let injector = Arc::new(InjectorService::new(storage.clone()));
    let debugger = Arc::new(DebugService::new(storage.clone()));

    tauri::Builder::default()
        .manage(AppState {
            storage,
            injector,
            debugger,
        })
        .invoke_handler(tauri::generate_handler![
            scan_processes,
            get_process_detail,
            analyze_file,
            list_projects,
            register_project,
            delete_project,
            analyze_project,
            discover_runtimes,
            list_runtime_configs,
            save_runtime_config,
            delete_runtime_config,
            debug_inspect_target,
            debug_launch,
            debug_attach_process,
            debug_list_processes,
            debug_list_sessions,
            debug_get_snapshot,
            debug_set_breakpoints,
            debug_detach_session,
            debug_parse_args,
            debug_check_launch_auth,
            debug_list_saved_targets,
            debug_save_target,
            debug_delete_saved_target,
            debug_start,
            debug_stop,
            debug_continue,
            debug_step_over,
            debug_step_into,
            debug_step_out,
            debug_pause,
            debug_get_stack,
            debug_get_variables,
            debug_expand_variables,
            debug_set_variable,
            debug_evaluate,
            debug_read_source,
            dialog_browse_debug_file,
            dialog_browse_directory,
            run_profile,
            list_profile_sessions,
            compare_profile_sessions,
            list_workflows,
            save_workflow,
            delete_workflow,
            run_workflow,
            list_workflow_runs,
            list_workflow_versions,
            list_events,
            clear_events,
            list_scripts,
            save_script,
            delete_script,
            run_script,
            list_plugins,
            save_plugin,
            get_settings,
            save_settings,
            get_ui_preferences,
            save_ui_preferences,
            clipboard_write_text,
            clipboard_read_text,
            inject_list_processes,
            inject_inspect_process,
            inject_attach,
            inject_detach,
            inject_status,
            inject_execute,
            inject_history,
            inject_clear_history,
            payloads_list,
            payloads_save_custom,
            payloads_delete_custom,
            payloads_check_modifies_state
        ])
        .run(tauri::generate_context!())
        .expect("error while running PyHornet Studio");
}
