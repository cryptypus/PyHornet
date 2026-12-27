use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use pyhornet_core::process::Architecture;
use pyhornet_core::runtime::PythonRuntimeInfo;
use pyhornet_core::script::ScriptExecutionResult;
use pyhornet_core::{hidden_command, PyHornetError, Result};
use serde::Deserialize;
use tracing::debug;

const PROBE_SNIPPET: &str = r#"import importlib.util, json, os, platform, site, sys
site_pkgs = None
try:
    pkgs = site.getsitepackages()
    site_pkgs = pkgs[0] if pkgs else None
except Exception:
    pass
print(json.dumps({
    "executable": sys.executable,
    "version": platform.python_version(),
    "arch": platform.architecture()[0],
    "machine": platform.machine(),
    "is_venv": (getattr(sys, "base_prefix", sys.prefix) != sys.prefix),
    "is_embedded": any(f.endswith("._pth") for f in os.listdir(os.path.dirname(sys.executable))),
    "site_packages": site_pkgs,
    "has_debugpy": importlib.util.find_spec("debugpy") is not None,
    "has_pip": importlib.util.find_spec("pip") is not None,
}))"#;

#[derive(Debug, Deserialize)]
struct ProbeOutput {
    executable: String,
    version: String,
    arch: String,
    machine: String,
    is_venv: bool,
    is_embedded: bool,
    site_packages: Option<String>,
    has_debugpy: bool,
    has_pip: bool,
}

/// Discover installed Python interpreters on Windows without mutating system PATH or Python.
pub fn discover_runtimes(extra_search_roots: &[PathBuf]) -> Vec<PythonRuntimeInfo> {
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();

    // 1. Windows Python Launcher (`py -0p`)
    if let Ok(output) = hidden_command("py").args(["-0p"]).output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            if let Some(path) = extract_path_from_py_launcher_line(line) {
                candidates.push((path, "py-launcher".to_string()));
            }
        }
    }

    // 2. PATH search via `where.exe python`
    if let Ok(output) = hidden_command("where.exe").arg("python").output()
        && output.status.success()
    {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.to_ascii_lowercase().contains("windowsapps") {
                candidates.push((PathBuf::from(trimmed), "PATH".to_string()));
            }
        }
    }

    // 3. Standard per-user and system install folders
    let mut roots = Vec::new();
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        roots.push(PathBuf::from(local_app_data).join("Programs").join("Python"));
    }
    roots.push(PathBuf::from(r"C:\Program Files"));
    roots.push(PathBuf::from(r"C:\"));
    roots.extend(extra_search_roots.iter().cloned());

    for root in roots {
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("python") || name == ".venv" || name == "venv" {
                    let direct = entry.path().join("python.exe");
                    if direct.is_file() {
                        candidates.push((direct, "filesystem".to_string()));
                    }
                    let scripts = entry.path().join("Scripts").join("python.exe");
                    if scripts.is_file() {
                        candidates.push((scripts, "venv".to_string()));
                    }
                }
            }
        }
    }

    // Deduplicate by normalized lowercase path and probe each interpreter.
    let mut seen = HashSet::new();
    let mut discovered = Vec::new();

    for (path, source) in candidates {
        if !path.is_file() {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or(path);
        let key = canonical.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        match probe_interpreter(&canonical, &source) {
            Ok(info) => discovered.push(info),
            Err(err) => debug!("Skipping interpreter '{}': {err}", canonical.display()),
        }
    }

    discovered.sort_by(|a, b| b.version.cmp(&a.version).then(a.executable_path.cmp(&b.executable_path)));
    discovered
}

/// Inspect a specific Python executable and return structured runtime metadata.
pub fn probe_interpreter(executable: &Path, discovery_source: &str) -> Result<PythonRuntimeInfo> {
    if !executable.is_file() {
        return Err(PyHornetError::NotFound(executable.to_path_buf()));
    }
    let output = hidden_command(executable)
        .args(["-I", "-c", PROBE_SNIPPET])
        .output()
        .map_err(|e| {
            PyHornetError::Runtime(format!(
                "failed to launch '{}': {e}",
                executable.display()
            ))
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(PyHornetError::Runtime(format!(
            "interpreter probe failed for '{}': {}",
            executable.display(),
            stderr.trim()
        )));
    }

    let probe: ProbeOutput = serde_json::from_slice(&output.stdout).map_err(|e| {
        PyHornetError::Runtime(format!(
            "invalid probe output from '{}': {e}",
            executable.display()
        ))
    })?;

    let architecture = parse_probe_architecture(&probe.arch, &probe.machine);
    let clean_path = strip_verbatim_prefix(&probe.executable);

    Ok(PythonRuntimeInfo {
        id: format!("rt-{}", simple_hash(&clean_path)),
        executable_path: clean_path,
        version: probe.version,
        architecture,
        is_embedded: probe.is_embedded,
        is_venv: probe.is_venv,
        site_packages: probe.site_packages,
        has_debugpy: probe.has_debugpy,
        has_pip: probe.has_pip,
        discovery_source: discovery_source.to_string(),
    })
}

/// Create an isolated virtual environment at `venv_dir` using `interpreter`.
pub fn create_virtual_env(interpreter: &Path, venv_dir: &Path) -> Result<PathBuf> {
    if !interpreter.is_file() {
        return Err(PyHornetError::NotFound(interpreter.to_path_buf()));
    }
    let output = hidden_command(interpreter)
        .args(["-m", "venv"])
        .arg(venv_dir)
        .output()?;
    if !output.status.success() {
        return Err(PyHornetError::Runtime(format!(
            "venv creation failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let venv_python = venv_dir.join("Scripts").join("python.exe");
    Ok(venv_python)
}

/// Execute Python script source inside a managed Python interpreter and capture stdout/stderr.
pub fn execute_script_source(
    interpreter: &Path,
    script_id: Option<String>,
    source: &str,
    working_dir: Option<&Path>,
    env_vars: &BTreeMap<String, String>,
) -> Result<ScriptExecutionResult> {
    if !interpreter.is_file() {
        return Err(PyHornetError::NotFound(interpreter.to_path_buf()));
    }
    let temp_script = std::env::temp_dir().join(format!(
        "pyhornet_script_{}.py",
        uuid::Uuid::new_v4()
    ));
    fs::write(&temp_script, source)?;

    let started = Instant::now();
    let mut cmd = hidden_command(interpreter);
    cmd.arg("-u").arg(&temp_script);
    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }
    for (k, v) in env_vars {
        cmd.env(k, v);
    }
    let output = cmd.output();
    let _ = fs::remove_file(&temp_script);

    let output = output?;
    Ok(ScriptExecutionResult {
        script_id,
        interpreter_path: interpreter.to_string_lossy().into_owned(),
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

fn extract_path_from_py_launcher_line(line: &str) -> Option<PathBuf> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Format: `-V:3.11 *        C:\Program Files\Python311\python.exe`
    let lower = trimmed.to_ascii_lowercase();
    let exe_idx = lower.rfind(".exe")?;
    let end = exe_idx + 4;
    let slice = &trimmed[..end];
    let drive_idx = slice.find(":\\")?;
    if drive_idx == 0 {
        return None;
    }
    Some(PathBuf::from(&slice[drive_idx - 1..]))
}

fn parse_probe_architecture(arch: &str, machine: &str) -> Architecture {
    let m = machine.to_ascii_lowercase();
    if m.contains("arm64") || m.contains("aarch64") {
        Architecture::Arm64
    } else if arch.starts_with("64") {
        Architecture::X64
    } else if arch.starts_with("32") {
        Architecture::X86
    } else {
        Architecture::Unknown
    }
}

fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

fn simple_hash(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_py_launcher_output_line() {
        let line = r" -V:3.11 *        C:\Program Files\Python311\python.exe";
        assert_eq!(
            extract_path_from_py_launcher_line(line),
            Some(PathBuf::from(r"C:\Program Files\Python311\python.exe"))
        );
    }

    #[test]
    fn discovers_local_python_runtime() {
        let runtimes = discover_runtimes(&[]);
        assert!(!runtimes.is_empty(), "expected at least one local Python runtime");
    }
}
