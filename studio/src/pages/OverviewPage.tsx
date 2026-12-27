import React, { useEffect, useState } from "react";
import { RefreshCw, Play, FolderPlus, Search, Workflow } from "lucide-react";
import { backend, formatBytes } from "../lib/tauri";
import type {
  NavPageId,
  ProcessInfo,
  ProjectRecord,
  PythonRuntimeInfo,
  RuntimeEvent,
  WorkflowExecutionRecord,
} from "../types";
import { Badge, Button, EmptyState, ErrorBanner, PanelHeader } from "../components/ui/Primitives";

interface Props {
  onNavigate: (page: NavPageId) => void;
}

export const OverviewPage: React.FC<Props> = ({ onNavigate }) => {
  const [processes, setProcesses] = useState<ProcessInfo[]>([]);
  const [runtimes, setRuntimes] = useState<PythonRuntimeInfo[]>([]);
  const [projects, setProjects] = useState<ProjectRecord[]>([]);
  const [runs, setRuns] = useState<WorkflowExecutionRecord[]>([]);
  const [events, setEvents] = useState<RuntimeEvent[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = async () => {
    setLoading(true);
    setError(null);
    try {
      const [p, r, pr, wr, ev] = await Promise.all([
        backend.scanProcesses(),
        backend.discoverRuntimes(),
        backend.listProjects(),
        backend.listWorkflowRuns(),
        backend.listEvents(12),
      ]);
      setProcesses(p);
      setRuntimes(r);
      setProjects(pr);
      setRuns(wr.slice(0, 8));
      setEvents(ev);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void refresh();
  }, []);

  const totalMem = processes.reduce((acc, p) => acc + p.memory_bytes, 0);

  return (
    <div className="h-full flex flex-col overflow-hidden">
      <div className="h-9 px-3 flex items-center justify-between bg-surface border-b border-border shrink-0">
        <div className="flex items-center gap-4 text-xs tabular-nums">
          <span className="font-semibold text-fg-primary">Workspace</span>
          <span className="text-fg-secondary">
            Processes: <strong className="text-fg-primary font-mono">{processes.length}</strong>
          </span>
          <span className="text-fg-secondary">
            Runtimes: <strong className="text-fg-primary font-mono">{runtimes.length}</strong>
          </span>
          <span className="text-fg-secondary">
            Projects: <strong className="text-fg-primary font-mono">{projects.length}</strong>
          </span>
          <span className="text-fg-secondary">
            Python RSS: <strong className="text-fg-primary font-mono">{formatBytes(totalMem)}</strong>
          </span>
        </div>
        <div className="flex items-center gap-1.5">
          <Button size="xs" onClick={() => onNavigate("debugger")}>
            <Play className="w-3 h-3" /> Debug
          </Button>
          <Button size="xs" onClick={() => onNavigate("projects")}>
            <FolderPlus className="w-3 h-3" /> Projects
          </Button>
          <Button size="xs" onClick={() => onNavigate("analyzer")}>
            <Search className="w-3 h-3" /> Analyze File
          </Button>
          <Button size="xs" onClick={() => onNavigate("workflows")}>
            <Workflow className="w-3 h-3" /> Workflows
          </Button>
          <Button size="xs" variant="primary" onClick={refresh} disabled={loading}>
            <RefreshCw className={`w-3 h-3 ${loading ? "animate-spin" : ""}`} /> Refresh
          </Button>
        </div>
      </div>

      <ErrorBanner message={error} onDismiss={() => setError(null)} />

      <div className="flex-1 grid grid-cols-12 grid-rows-2 min-h-0 divide-x divide-y divide-border overflow-hidden">
        {/* Running Python Processes */}
        <section className="col-span-7 row-span-1 flex flex-col min-h-0 bg-app">
          <PanelHeader
            title="Running Python Processes"
            right={
              <Button size="xs" variant="ghost" onClick={() => onNavigate("processes")}>
                Open Processes
              </Button>
            }
          />
          <div className="flex-1 overflow-auto">
            {processes.length === 0 ? (
              <EmptyState
                title="No accessible Python processes detected."
                action={
                  <Button size="xs" onClick={refresh}>
                    Scan Now
                  </Button>
                }
              />
            ) : (
              <table className="w-full text-xs border-collapse">
                <thead className="bg-panel sticky top-0 text-2xs text-fg-secondary border-b border-border">
                  <tr>
                    <th className="text-left font-medium px-3 py-1.5">PID</th>
                    <th className="text-left font-medium px-3 py-1.5">Base</th>
                    <th className="text-left font-medium px-3 py-1.5">Version</th>
                    <th className="text-left font-medium px-3 py-1.5">Arch</th>
                    <th className="text-right font-medium px-3 py-1.5">Memory</th>
                    <th className="text-left font-medium px-3 py-1.5">Status</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border-subtle font-mono tabular-nums">
                  {processes.slice(0, 12).map((p) => (
                    <tr key={p.pid} className="hover:bg-hover">
                      <td className="px-3 py-1 text-accent-bright">{p.pid}</td>
                      <td className="px-3 py-1 font-sans text-fg-primary">{p.base_name}</td>
                      <td className="px-3 py-1">{p.python_version}</td>
                      <td className="px-3 py-1 uppercase">{p.architecture}</td>
                      <td className="px-3 py-1 text-right">{formatBytes(p.memory_bytes)}</td>
                      <td className="px-3 py-1">
                        <Badge tone={p.is_managed ? "accent" : "neutral"}>{p.debug_status}</Badge>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>

        {/* Installed Python Runtimes */}
        <section className="col-span-5 row-span-1 flex flex-col min-h-0 bg-app">
          <PanelHeader
            title="Python Installations"
            right={
              <Button size="xs" variant="ghost" onClick={() => onNavigate("runtimes")}>
                Manage
              </Button>
            }
          />
          <div className="flex-1 overflow-auto">
            {runtimes.length === 0 ? (
              <EmptyState title="No Python interpreters discovered yet." />
            ) : (
              <table className="w-full text-xs border-collapse">
                <thead className="bg-panel sticky top-0 text-2xs text-fg-secondary border-b border-border">
                  <tr>
                    <th className="text-left font-medium px-3 py-1.5">Version</th>
                    <th className="text-left font-medium px-3 py-1.5">Arch</th>
                    <th className="text-left font-medium px-3 py-1.5">Executable</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border-subtle font-mono">
                  {runtimes.map((rt) => (
                    <tr key={rt.id} className="hover:bg-hover">
                      <td className="px-3 py-1 text-accent-bright">{rt.version}</td>
                      <td className="px-3 py-1 uppercase">{rt.architecture}</td>
                      <td className="px-3 py-1 truncate max-w-[260px]" title={rt.executable_path}>
                        {rt.executable_path}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>

        {/* Projects & Recent Workflow Executions */}
        <section className="col-span-6 row-span-1 flex flex-col min-h-0 bg-app">
          <PanelHeader
            title="Recent Projects & Workflow Runs"
            right={
              <Button size="xs" variant="ghost" onClick={() => onNavigate("workflows")}>
                Workflows
              </Button>
            }
          />
          <div className="flex-1 grid grid-cols-2 divide-x divide-border min-h-0 overflow-hidden">
            <div className="overflow-auto">
              {projects.length === 0 ? (
                <EmptyState
                  title="No registered projects."
                  action={
                    <Button size="xs" onClick={() => onNavigate("projects")}>
                      Register Project
                    </Button>
                  }
                />
              ) : (
                <ul className="divide-y divide-border-subtle">
                  {projects.map((p) => (
                    <li key={p.id} className="px-3 py-2 hover:bg-hover">
                      <div className="flex items-center justify-between">
                        <span className="font-medium text-fg-primary">{p.name}</span>
                        <Badge>{p.frameworks[0] ?? "standard"}</Badge>
                      </div>
                      <div className="text-2xs font-mono text-fg-muted truncate mt-0.5">{p.directory}</div>
                    </li>
                  ))}
                </ul>
              )}
            </div>
            <div className="overflow-auto">
              {runs.length === 0 ? (
                <EmptyState title="No workflow executions recorded." />
              ) : (
                <ul className="divide-y divide-border-subtle">
                  {runs.map((r) => (
                    <li key={r.run_id} className="px-3 py-2 hover:bg-hover flex items-center justify-between gap-2">
                      <div className="min-w-0">
                        <div className="text-xs text-fg-primary truncate">{r.workflow_name}</div>
                        <div className="text-2xs font-mono text-fg-muted">
                          {r.steps.length} step(s)
                        </div>
                      </div>
                      <Badge tone={r.status === "succeeded" ? "accent" : "danger"}>{r.status}</Badge>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </div>
        </section>

        {/* Recent Runtime Events */}
        <section className="col-span-6 row-span-1 flex flex-col min-h-0 bg-app">
          <PanelHeader
            title="Recent Runtime Events"
            right={
              <Button size="xs" variant="ghost" onClick={() => onNavigate("events")}>
                Event Monitor
              </Button>
            }
          />
          <div className="flex-1 overflow-auto">
            {events.length === 0 ? (
              <EmptyState title="No runtime events logged." />
            ) : (
              <table className="w-full text-xs border-collapse font-mono">
                <thead className="bg-panel sticky top-0 text-2xs text-fg-secondary border-b border-border font-sans">
                  <tr>
                    <th className="text-left font-medium px-3 py-1.5">Category</th>
                    <th className="text-left font-medium px-3 py-1.5">PID</th>
                    <th className="text-left font-medium px-3 py-1.5">Message</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border-subtle">
                  {events.map((ev) => (
                    <tr key={ev.id} className="hover:bg-hover">
                      <td className="px-3 py-1">
                        <Badge>{ev.category}</Badge>
                      </td>
                      <td className="px-3 py-1">{ev.pid}</td>
                      <td className="px-3 py-1 truncate max-w-[320px]">{ev.message}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>
      </div>
    </div>
  );
};
