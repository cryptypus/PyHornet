<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/branding/logo-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/branding/logo-light.svg" />
    <img alt="PyHornet" src="assets/branding/logo-dark.svg" width="320" />
  </picture>

  <p><strong>Get inside your Python runtime.</strong></p>
  <p>Windows-native tool for discovering, inspecting, debugging, profiling, and executing code inside live Python processes — built on one shared Rust core with both a CLI (<code>pyhornet.exe</code>) and desktop app (<code>pyhornet-studio.exe</code>).</p>
</div>

---

## Screenshots

### Runtime Injection
Attach to a running Python process, execute Python snippets or payloads from the built-in library, and inspect captured `stdout`, `stderr`, return values, and tracebacks without stopping the host process.

![PyHornet Runtime Injection](assets/screenshots/studio-injection.png)

### Debugger
Launch `.py`/`.pyw` scripts or supported packaged Python `.exe` bundles, inspect call stacks and variables (with live editing), attach to running processes, and stream output in the console.

![PyHornet Debugger](assets/screenshots/studio-debugger.png)

### Process Discovery
Scan accessible Windows processes to identify standalone, PyInstaller, and embedded CPython runtimes along with loaded DLLs, threads, architecture, and command lines.

![PyHornet Process Discovery](assets/screenshots/studio-processes.png)

### Static File & Bundle Analyzer
Inspect `.py`, `.pyc`, `.pyd`, `.whl`, `.zip`, `.pyz`, and `.exe` files without executing them. Detects PyInstaller, cx_Freeze, Nuitka, and embedded CPython runtimes, and rejects non-Python native executables.

![PyHornet File Analyzer](assets/screenshots/studio-analyzer.png)

---

## Documentation & Use Cases

- [Docs Index](docs/README.md)
- [Runtime Injection](docs/runtime-injection.md)
- [Debugging](docs/debugging.md)
- [CLI Reference](docs/cli-reference.md)
- [Use Cases](docs/use-cases.md)
- [Architecture](docs/architecture.md)

Quick links to runnable examples:
- Sample app: [`examples/sample_app/app.py`](examples/sample_app/app.py)
- Diagnostic scripts: [`examples/scripts/`](examples/scripts/)

---

## Capabilities

| Area | Crate(s) | What It Does |
| --- | --- | --- |
| Process Discovery | [`pyhornet-process`](crates/pyhornet-process/src/lib.rs) | Discovers accessible Python processes, runtime DLLs, threads, memory, architecture, and command lines. |
| Static Detection | [`pyhornet-scanner`](crates/pyhornet-scanner/src/lib.rs) | Classifies Python sources, bytecode, wheels, ZipApps, PyInstaller, cx_Freeze, Nuitka, and embedded runtimes without execution. |
| Runtime Injection | [`pyhornet-injector`](crates/pyhornet-injector/src/lib.rs), [`pyhornet-payloads`](crates/pyhornet-payloads/src/lib.rs) | Executes Python code and 18 built-in payloads inside running Python processes via `executor.dll` (`\\.\pipe\executor_<PID>`) or `pyhornet_agent`'s local TCP bridge. Zero-dependency stdlib fallback handles stripped/frozen runtimes missing modules like `json`. |
| Debugging | [`pyhornet-debugger`](crates/pyhornet-debugger/src/lib.rs), [`python-agent`](python-agent/pyhornet_agent/) | Non-blocking DAP debugging for `.py`/`.pyw` scripts (breakpoints, pause/continue, stepping, stack frames, variable editing, REPL, exception reporting) and Launch & Monitor for packaged Python `.exe` bundles. |
| Project Analysis | [`pyhornet-projects`](crates/pyhornet-projects/src/lib.rs) | Parses manifests (`pyproject.toml`, `requirements.txt`, `setup.cfg`, `Pipfile`, `environment.yml`), detects venvs/frameworks, and builds import graphs. |
| Profiling | [`pyhornet-profiler`](crates/pyhornet-profiler/src/lib.rs) | Captures function/module/thread timings and `tracemalloc` memory timelines with A/B session diffing. |
| Workflows | [`pyhornet-workflows`](crates/pyhornet-workflows/src/lib.rs) | Runs on-demand DAG workflows (`Check Python Runtime`, `Execute Python Script`, conditions, variables, delays, JSON export). |
| Storage | [`pyhornet-storage`](crates/pyhornet-storage/src/lib.rs) | Bundled WAL-mode SQLite database shared by CLI and Studio. |

---

## Installation

Run `dist\PyHornet-Setup.exe`:

- Default install directory: `C:\Program Files\PyHornet` (or any writable per-user directory without elevation).
- Adds `<InstallDir>\cli` to Windows `PATH` (reverted cleanly on uninstall).
- Packages `cli\pyhornet.exe`, `studio\pyhornet-studio.exe`, `executor.dll`, `python-agent\`, `docs\`, and `examples\`.

Silent install / uninstall:

```powershell
.\PyHornet-Setup.exe --install-dir "C:\Tools\PyHornet" --silent --scope user
"C:\Tools\PyHornet\PyHornet-Uninstall.exe" --uninstall --silent
```

---

## Quick Start (CLI)

```powershell
# Scan running Python processes
pyhornet scan

# Run code or a diagnostic script inside a live Python process
pyhornet inject list
pyhornet inject run --pid 4820 --code "import sys; print(sys.version)"
pyhornet inject payloads run runtime-info --pid 4820

# Inspect a binary without running it
pyhornet detect .\dist\MyApp.exe

# Launch and debug a Python script
pyhornet debug launch .\examples\sample_app\app.py --stop-on-entry --bp 18

# Profile a script
pyhornet launch .\examples\sample_app\app.py --profile
```

See [CLI Reference](docs/cli-reference.md) and [Use Cases](docs/use-cases.md) for all commands and examples.

---

## Building from Source

Prerequisites: Windows 10/11 (x64), Rust stable with MSVC Build Tools + Windows SDK (`rc.exe`), Node.js 20+, `pnpm`, WebView2 Runtime, Python 3.9+.

```powershell
# 1. Build frontend
cd studio && pnpm install && pnpm run build && cd ..

# 2. Build CLI & Studio
cargo build --release -p pyhornet-cli
cargo build --manifest-path studio\src-tauri\Cargo.toml --release

# 3. Build self-contained installer
cargo build --release -p pyhornet-setup
Copy-Item target\release\PyHornet-Setup.exe dist\PyHornet-Setup.exe -Force
```

Run tests:

```powershell
cargo test --workspace
$env:PYTHONPATH = "$PWD\python-agent"
python -m unittest discover -s python-agent\tests -v
```

---

## Security

- Explicit user action is required for launching, attaching, and executing code.
- Respects Windows OS access controls (`OpenProcess` permissions, integrity levels, architecture checks).
- Never silently installs packages into system Python installations.
- Redacts keys matching `password`, `token`, `secret`, `api_key`, `credential`, `auth`, and `cookie` by default.

---

## License

[MIT](LICENSE)
