import React, { FormEvent, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  Activity,
  Archive,
  ArrowDownToLine,
  Check,
  ChevronRight,
  CirclePause,
  CirclePlay,
  ClipboardPaste,
  Copy,
  Download,
  ExternalLink,
  FolderOpen,
  Gauge,
  Globe2,
  HardDriveDownload,
  History,
  LoaderCircle,
  MoreHorizontal,
  Pause,
  Play,
  Plus,
  RefreshCw,
  Search,
  Settings2,
  ShieldCheck,
  Trash2,
  X,
  Zap,
} from "lucide-react";
import type { DownloadTask, Settings, TaskStatus, UrlInfo } from "./types";

type NewTaskForm = { url: string; fileName: string; saveDir: string; connections: number | "auto"; start: boolean; conflict: string };

const DEFAULT_DOWNLOAD_DIR = "C:\\Users\\hahaen\\Desktop";

const fallbackSettings: Settings = {
  default_download_dir: DEFAULT_DOWNLOAD_DIR,
  default_connections: 0,
  max_active_tasks: 3,
  auto_start: true,
  auto_verify: true,
  open_folder_after_download: false,
  send_notification: true,
  speed_limit_bps: null,
  timeout_seconds: 600,
  retry_count: 3,
  retry_interval_seconds: 3,
  theme: "light",
};

const statusLabels: Record<TaskStatus, string> = {
  waiting: "等待中",
  downloading: "下载中",
  paused: "已暂停",
  completed: "已完成",
  failed: "下载失败",
  cancelled: "已取消",
  merging: "正在合并",
  verifying: "正在校验",
};

const IN_PROGRESS_STATUSES: TaskStatus[] = ["waiting", "downloading", "paused", "merging", "verifying"];

export function isInProgressTask(task: DownloadTask) {
  return IN_PROGRESS_STATUSES.includes(task.status);
}

export function formatBytes(value: number | null | undefined) {
  if (value === null || value === undefined || Number.isNaN(value)) return "未知大小";
  if (value < 1024) return `${value} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let size = value;
  let unit = -1;
  do {
    size /= 1024;
    unit += 1;
  } while (size >= 1024 && unit < units.length - 1);
  return `${size.toFixed(size >= 100 ? 0 : size >= 10 ? 1 : 2)} ${units[unit]}`;
}

export function formatSpeed(value: number) {
  return value > 0 ? `${formatBytes(value)}/s` : "—";
}

export function normalizeTask(value: DownloadTask): DownloadTask {
  const raw = value as unknown as Record<string, unknown>;
  const numberField = (snakeCase: string, camelCase: string, fallback: number) => {
    const candidate = raw[snakeCase] ?? raw[camelCase];
    return typeof candidate === "number" && Number.isFinite(candidate) ? candidate : fallback;
  };
  const nullableNumberField = (snakeCase: string, camelCase: string) => {
    const candidate = raw[snakeCase] ?? raw[camelCase];
    return typeof candidate === "number" && Number.isFinite(candidate) && candidate > 0 ? candidate : null;
  };

  const downloadedBytes = numberField("downloaded_bytes", "downloadedBytes", 0);
  const totalBytes = nullableNumberField("total_bytes", "totalBytes")
    ?? (value.status === "completed" && downloadedBytes > 0 ? downloadedBytes : null);
  const connectionMode = raw.connection_mode === "auto" || raw.connection_mode === "manual" ? raw.connection_mode : null;
  const normalizedSegments = Array.isArray(raw.segments)
    ? raw.segments.map((rawSegment, index) => {
      const segment = rawSegment as Record<string, unknown>;
      const downloaded = typeof segment.downloaded === "number" && Number.isFinite(segment.downloaded) ? segment.downloaded : 0;
      const completed = segment.completed === true;
      const inheritedStatus = completed ? "completed" : value.status === "downloading" ? "downloading" : value.status === "paused" ? "paused" : "waiting";
      const rawStatus = typeof segment.status === "string" ? segment.status : null;
      // 兼容旧版任务：后端曾把正在运行的分段恢复成 waiting，但任务本身已经是 downloading。
      const status = rawStatus === "waiting" && value.status === "downloading" && !completed
        ? "downloading"
        : rawStatus ?? inheritedStatus;
      return {
        index: typeof segment.index === "number" ? segment.index : index,
        start: typeof segment.start === "number" ? segment.start : 0,
        end: typeof segment.end === "number" ? segment.end : 0,
        downloaded,
        completed,
        status: ["waiting", "downloading", "paused", "completed", "cancelled", "failed"].includes(status)
          ? status as DownloadTask["segments"][number]["status"]
          : "waiting",
      };
    })
    : [];
  const fallbackConnections = numberField("connections", "connections", 1);
  const fallbackSegments = normalizedSegments.length === 0 && value.supports_range === true && totalBytes && value.status !== "completed"
    ? Array.from({ length: Math.min(32, Math.max(1, fallbackConnections)) }, (_, index) => {
      const count = Math.min(32, Math.max(1, fallbackConnections));
      const each = Math.floor(totalBytes / count);
      const start = index * each;
      const end = index === count - 1 ? totalBytes - 1 : start + each - 1;
      return { index, start, end, downloaded: 0, completed: false, status: value.status === "downloading" ? "downloading" as const : "waiting" as const };
    })
    : [];

  return {
    ...value,
    segments: normalizedSegments.length > 0 ? normalizedSegments : fallbackSegments,
    total_bytes: totalBytes,
    downloaded_bytes: downloadedBytes,
    connection_mode: connectionMode,
    speed_bps: numberField("speed_bps", "speedBps", 0),
    eta_seconds: nullableNumberField("eta_seconds", "etaSeconds"),
  };
}

export function mergeTask(current: DownloadTask[], incoming: DownloadTask[]) {
  const latest = new Map(incoming.map((task) => [task.id, normalizeTask(task)]));
  const merged = current.map((task) => {
    const next = latest.get(task.id);
    if (!next) return task;
    const incomingHasOnlySyntheticSegments = next.supports_range === true
      && next.segments.length > 0
      && task.segments.length > 0
      && next.segments.every((segment) => segment.downloaded === 0)
      && task.segments.some((segment) => segment.downloaded > 0);
    const incomingRegressesSegments = next.supports_range === true
      && task.segments.length > 0
      && (next.segments.length === 0 || incomingHasOnlySyntheticSegments);
    if (task.updated_at > next.updated_at || incomingRegressesSegments) return task;
    // Rust 端的时间戳按秒保存，启动后的多个事件可能拥有相同时间戳。
    // 轮询或事件乱序时，不能让较小的总进度覆盖已经展示的进度。
    if (task.updated_at === next.updated_at && next.downloaded_bytes < task.downloaded_bytes) {
      return {
        ...next,
        downloaded_bytes: task.downloaded_bytes,
        segments: task.segments.length > next.segments.length ? task.segments : next.segments,
      };
    }
    return next;
  });
  const existingIds = new Set(current.map((task) => task.id));
  return [...merged, ...incoming.filter((task) => !existingIds.has(task.id)).map(normalizeTask)];
}

export function formatEta(value: number | null) {
  if (value === null || !Number.isFinite(value)) return "计算中";
  if (value < 60) return `${Math.max(1, Math.round(value))} 秒`;
  const minutes = Math.floor(value / 60);
  const seconds = Math.round(value % 60);
  return `${minutes} 分 ${seconds.toString().padStart(2, "0")} 秒`;
}

export function progressOf(task: DownloadTask) {
  if (!task.total_bytes) return 0;
  return Math.min(100, Math.round((task.downloaded_bytes / task.total_bytes) * 1000) / 10);
}

export function progressOfSegment(segment: DownloadTask["segments"][number]) {
  const size = Math.max(1, segment.end - segment.start + 1);
  return Math.min(100, Math.round((segment.downloaded / size) * 1000) / 10);
}

export function activeSegmentsOf(task: DownloadTask) {
  if (task.status === "downloading") {
    return task.segments.filter((segment) => !segment.completed && (segment.status === "downloading" || segment.status === "waiting")).length;
  }
  return task.segments.filter((segment) => segment.status === "downloading").length;
}

function segmentStatusLabel(status: DownloadTask["segments"][number]["status"]) {
  return status === "downloading" ? "下载中" : status === "completed" ? "完成" : status === "paused" ? "暂停" : status === "failed" ? "失败" : status === "cancelled" ? "已取消" : "等待";
}

function App() {
  const [tasks, setTasks] = useState<DownloadTask[]>([]);
  const [settings, setSettings] = useState<Settings>(fallbackSettings);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [showNew, setShowNew] = useState(false);
  const [showSettings, setShowSettings] = useState(false);
  const [filter, setFilter] = useState<"all" | "downloading" | "completed">("all");
  const [query, setQuery] = useState("");
  const [notice, setNotice] = useState<{ type: "success" | "error" | "info"; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [pendingTaskId, setPendingTaskId] = useState<string | null>(null);
  const [newTask, setNewTask] = useState<NewTaskForm>({ url: "", fileName: "", saveDir: DEFAULT_DOWNLOAD_DIR, connections: "auto", start: true, conflict: "rename" });

  const selected = tasks.find((task) => task.id === selectedId) ?? null;
  const activeCount = tasks.filter(isInProgressTask).length;
  const totalSpeed = tasks.reduce((sum, task) => sum + (task.status === "downloading" ? task.speed_bps : 0), 0);
  const hasActiveDownload = tasks.some((task) => task.status === "downloading");
  const visibleTasks = useMemo(() => tasks
    .filter((task) => filter === "all" || (filter === "downloading" ? isInProgressTask(task) : task.status === "completed"))
    .filter((task) => !query || `${task.file_name} ${task.url}`.toLowerCase().includes(query.toLowerCase()))
    .sort((a, b) => b.updated_at.localeCompare(a.updated_at)), [filter, query, tasks]);

  useEffect(() => {
    let disposed = false;
    let dispose: (() => void) | undefined;
    void (async () => {
      dispose = await listen<DownloadTask>("task-updated", (event) => {
        setTasks((current) => mergeTask(current, [event.payload]));
      });
      if (disposed) {
        dispose();
        return;
      }
      await loadData();
    })();
    return () => {
      disposed = true;
      dispose?.();
    };
  }, []);

  useEffect(() => {
    if (!hasActiveDownload) return undefined;
    const timer = window.setInterval(() => {
      void invoke<DownloadTask[]>("list_tasks").then((latestTasks) => {
        setTasks((current) => mergeTask(current, latestTasks));
      }).catch(() => undefined);
    }, 750);
    return () => window.clearInterval(timer);
  }, [hasActiveDownload]);

  useEffect(() => {
    void navigator.clipboard?.readText().then((text) => {
      if (/^https?:\/\//i.test(text.trim())) setNotice({ type: "info", text: "检测到剪贴板中的下载地址，新建任务时可以一键粘贴。" });
    }).catch(() => undefined);
  }, []);

  useEffect(() => {
    if (!notice) return;
    const timeout = window.setTimeout(() => setNotice(null), 4500);
    return () => window.clearTimeout(timeout);
  }, [notice]);

  async function loadData() {
    try {
      const [loadedTasks, loadedSettings] = await Promise.all([
        invoke<DownloadTask[]>("list_tasks"),
        invoke<Settings>("get_settings"),
      ]);
      setTasks((current) => mergeTask(current, loadedTasks));
      setSettings(loadedSettings);
      setNewTask((current) => ({ ...current, saveDir: loadedSettings.default_download_dir, connections: loadedSettings.default_connections === 0 ? "auto" : loadedSettings.default_connections, start: loadedSettings.auto_start }));
      if (loadedTasks[0]) setSelectedId((current) => current ?? loadedTasks[0].id);
    } catch (error) {
      showError(error);
    }
  }

  function showError(error: unknown) {
    setNotice({ type: "error", text: error instanceof Error ? error.message : String(error) });
  }

  async function run(action: () => Promise<void>, success?: string) {
    try {
      await action();
      if (success) setNotice({ type: "success", text: success });
      return true;
    } catch (error) {
      showError(error);
      return false;
    }
  }

  async function createDownload(event: FormEvent) {
    event.preventDefault();
    if (!/^https?:\/\//i.test(newTask.url.trim())) {
      setNotice({ type: "error", text: "请输入有效的 HTTP 或 HTTPS 下载地址。" });
      return;
    }
    setBusy(true);
    try {
      const info = await invoke<UrlInfo>("inspect_url", { url: newTask.url.trim() });
      const task = await invoke<DownloadTask>("create_task", {
        url: newTask.url.trim(),
        fileName: newTask.fileName.trim() || info.file_name,
        saveDir: newTask.saveDir.trim() || settings.default_download_dir,
        connections: newTask.connections === "auto" ? 0 : Math.max(1, Math.min(32, Number(newTask.connections) || 1)),
        metadata: info,
        conflict: newTask.conflict,
      });
      setTasks((current) => [task, ...current]);
      setSelectedId(null);
      setShowNew(false);
      if (newTask.start) {
        const started = await invoke<DownloadTask>("start_task", { taskId: task.id });
        setTasks((current) => mergeTask(current, [started]));
      }
      setNotice({ type: "success", text: info.supports_range ? "任务已创建，正在进行分段下载。" : "服务器不支持 Range，已自动使用单连接下载。" });
    } catch (error) {
      showError(error);
    } finally {
      setBusy(false);
    }
  }

  async function pasteUrl() {
    try {
      const text = await navigator.clipboard.readText();
      if (text) setNewTask((current) => ({ ...current, url: text.trim() }));
    } catch {
      setNotice({ type: "info", text: "无法读取剪贴板，请手动粘贴下载地址。" });
    }
  }

  async function browseForFolder(target: "new" | "settings") {
    await run(async () => {
      const initialPath = target === "new" ? newTask.saveDir : settings.default_download_dir;
      const path = await invoke<string | null>("choose_directory", { initialPath });
      if (!path) return;
      if (target === "new") setNewTask((current) => ({ ...current, saveDir: path }));
      else setSettings((current) => ({ ...current, default_download_dir: path }));
    });
  }

  async function saveSettings() {
    await run(async () => {
      const saved = await invoke<Settings>("save_settings", { settings });
      setSettings(saved);
      setShowSettings(false);
      setNewTask((current) => ({ ...current, saveDir: saved.default_download_dir, connections: saved.default_connections === 0 ? "auto" : saved.default_connections, start: saved.auto_start }));
    }, "设置已保存");
  }

  async function controlTask(task: DownloadTask, action: "start_task" | "pause_task" | "resume_task") {
    if (pendingTaskId === task.id) return;
    setPendingTaskId(task.id);
    try {
      await run(async () => {
        const updated = await invoke<DownloadTask>(action, { taskId: task.id });
        setTasks((current) => mergeTask(current, [updated]));
      });
    } finally {
      setPendingTaskId((current) => current === task.id ? null : current);
    }
  }

  async function deleteTask(task: DownloadTask) {
    const message = task.status === "downloading" || task.status === "paused" || task.status === "waiting"
      ? `删除“${task.file_name}”？下载将停止并清理临时文件，正式文件不会被删除。`
      : `删除“${task.file_name}”的任务记录？正式文件不会被删除。`;
    if (!window.confirm(message)) return;
    const deleted = await run(() => invoke("delete_task", { taskId: task.id, deleteTemp: true }).then(() => undefined), "任务已删除");
    if (!deleted) return;
    setTasks((current) => current.filter((currentTask) => currentTask.id !== task.id));
    setSelectedId((current) => current === task.id ? null : current);
  }

  function openNewDialog() {
    setNewTask({ url: "", fileName: "", saveDir: settings.default_download_dir, connections: settings.default_connections === 0 ? "auto" : settings.default_connections, start: settings.auto_start, conflict: "rename" });
    setShowNew(true);
  }

  return (
    <div className={`app-shell theme-${settings.theme}`}>
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark"><img src="/HaHaen-IDM-icon-v2.png" alt="HaHaen" /></div>
          <div><strong>HaHaen-IDM</strong><span>分流下载器</span></div>
        </div>
        <div className="sidebar-section-label">工作区</div>
        <nav className="nav-list">
          <button className={`nav-item active`}><Archive size={18} /><span>全部任务</span><b>{tasks.length}</b></button>
          <button className={`nav-item ${filter === "downloading" ? "selected" : ""}`} onClick={() => setFilter("downloading")}><Activity size={18} /><span>进行中</span><b>{activeCount}</b></button>
          <button className={`nav-item ${filter === "completed" ? "selected" : ""}`} onClick={() => setFilter("completed")}><Check size={18} /><span>已完成</span><b>{tasks.filter((task) => task.status === "completed").length}</b></button>
        </nav>
        <div className="sidebar-spacer" />
        <div className="sidebar-tip"><Zap size={16} /><div><strong>绿色便携版</strong><span>数据保存在软件目录 data 文件夹中</span></div></div>
        <button className="nav-item settings-link" onClick={() => setShowSettings(true)}><Settings2 size={18} /><span>设置</span><ChevronRight size={16} /></button>
        <div className="sidebar-version">HaHaen-IDM v0.1 · Windows 11</div>
      </aside>

      <main className="main-content">
        <header className="topbar">
          <div><div className="eyebrow">下载中心 / 我的任务</div><h1>全部任务</h1></div>
          <div className="topbar-actions"><div className="online-pill"><span className="pulse-dot" />服务就绪</div><button className="icon-button" title="刷新" onClick={() => void loadData()}><RefreshCw size={18} /></button><button className="avatar-button"><img src="/HaHaen-IDM-icon-v2.png" alt="用户" /></button></div>
        </header>

        <section className="hero-card">
          <div className="hero-copy"><div className="hero-kicker"><span className="sparkle">✦</span> HaHaen 让下载更从容</div><h2>把等待交给分段连接<br /><em>把速度留给你</em></h2><p>支持断点续传，最多 32 个连接并发下载。文件始终保存在你选择的目录中。</p><button className="primary-button hero-button" onClick={openNewDialog}><Plus size={18} />新建下载任务</button></div>
          <div className="hero-visual"><div className="orb orb-one" /><div className="orb orb-two" /><img src="/HaHaen-IDM-icon-v2.png" alt="HaHaen 吉祥物" /></div>
        </section>

        <section className="metrics-grid">
          <Metric icon={<Download size={18} />} label="活动任务" value={`${activeCount}`} suffix="个" tone="blue" />
          <Metric icon={<Gauge size={18} />} label="总下载速度" value={formatSpeed(totalSpeed).replace("/s", "")} suffix={totalSpeed > 0 ? "/s" : ""} tone="orange" />
          <Metric icon={<ShieldCheck size={18} />} label="完成文件" value={`${tasks.filter((task) => task.status === "completed").length}`} suffix="个" tone="green" />
          <Metric icon={<History size={18} />} label="待处理任务" value={`${tasks.filter((task) => ["waiting", "paused", "failed"].includes(task.status)).length}`} suffix="个" tone="purple" />
        </section>

        <section className="task-section">
          <div className="section-heading"><div><h2>下载任务</h2><span>{visibleTasks.length} 个任务 · 自动保存进度</span></div><div className="section-tools"><div className="search-box"><Search size={16} /><input value={query} onChange={(event) => setQuery(event.target.value)} placeholder="搜索文件名或地址" /></div><button className="filter-button" onClick={() => setFilter(filter === "all" ? "downloading" : filter === "downloading" ? "completed" : "all")}>{filter === "all" ? "全部" : filter === "downloading" ? "进行中" : "已完成"}<ChevronRight size={15} /></button></div></div>
           {visibleTasks.length === 0 ? <EmptyState onNew={openNewDialog} /> : <div className="task-list">{visibleTasks.map((task) => <TaskCard key={task.id} task={task} selected={task.id === selectedId} pending={pendingTaskId === task.id} onSelect={() => setSelectedId(task.id)} onControl={controlTask} onDelete={deleteTask} onOpenFolder={() => void run(() => invoke("open_folder", { path: task.save_dir }).then(() => undefined))} />)}</div>}
        </section>
        <footer className="statusbar"><span><span className="status-dot" />本地运行 · 不上传任何下载信息</span><span>{activeCount > 0 ? `${activeCount} 个任务正在处理` : "当前没有活动下载"} · {formatSpeed(totalSpeed)}</span></footer>
      </main>

      {notice && <div className={`toast ${notice.type}`}><span>{notice.type === "success" ? <Check size={17} /> : notice.type === "error" ? <X size={17} /> : <Activity size={17} />}</span>{notice.text}<button onClick={() => setNotice(null)}><X size={14} /></button></div>}
      {showNew && <NewDownloadModal value={newTask} setValue={setNewTask} busy={busy} onSubmit={createDownload} onClose={() => setShowNew(false)} onPaste={pasteUrl} onBrowse={() => void browseForFolder("new")} />}
      {showSettings && <SettingsModal value={settings} setValue={setSettings} onClose={() => setShowSettings(false)} onSave={() => void saveSettings()} onBrowse={() => void browseForFolder("settings")} />}
      {selected && <TaskDetail task={selected} onClose={() => setSelectedId(null)} onOpenFile={() => void run(() => invoke("open_file", { path: `${selected.save_dir}\\${selected.file_name}` }).then(() => undefined))} onOpenFolder={() => void run(() => invoke("open_folder", { path: selected.save_dir }).then(() => undefined))} onCopy={() => void navigator.clipboard.writeText(selected.url).then(() => setNotice({ type: "success", text: "下载地址已复制" }))} />}
    </div>
  );
}

function Metric({ icon, label, value, suffix, tone }: { icon: React.ReactNode; label: string; value: string; suffix: string; tone: string }) {
  return <div className="metric-card"><div className={`metric-icon ${tone}`}>{icon}</div><div><span>{label}</span><strong>{value}<small>{suffix}</small></strong></div></div>;
}

function EmptyState({ onNew }: { onNew: () => void }) {
  return <div className="empty-state"><div className="empty-logo"><img src="/HaHaen-IDM-icon-v2.png" alt="HaHaen" /></div><h3>还没有下载任务</h3><p>粘贴一个链接，开始你的第一次高速下载。</p><button className="primary-button" onClick={onNew}><Plus size={18} />新建下载</button><span className="empty-hint"><ClipboardPaste size={14} />支持 HTTP / HTTPS 链接</span></div>;
}

function SegmentProgress({ task, detailed = false }: { task: DownloadTask; detailed?: boolean }) {
  if (!task.segments.length) return null;
  const active = activeSegmentsOf(task);
  return <div className={`segment-progress-wrap ${detailed ? "detailed" : ""}`}>
    <div className="segment-progress-head"><span>{task.segments.length} 个连接 · {active} 个正在下载</span><span>{task.segments.filter((segment) => segment.completed).length}/{task.segments.length} 个分段完成</span></div>
    <div className="segment-progress-grid">
      {task.segments.map((segment) => <div className={`segment-cell ${segment.status}`} key={segment.index} title={`连接 ${segment.index + 1}：${segmentStatusLabel(segment.status)}，${progressOfSegment(segment)}%`}>
        <span className="segment-cell-track"><i style={{ width: `${progressOfSegment(segment)}%` }} /></span>
        {detailed && <span className="segment-cell-label">连接 {segment.index + 1}<small>{progressOfSegment(segment)}% · {segmentStatusLabel(segment.status)}</small></span>}
      </div>)}
    </div>
  </div>;
}

function TaskCard({ task, selected, pending, onSelect, onControl, onDelete, onOpenFolder }: { task: DownloadTask; selected: boolean; pending: boolean; onSelect: () => void; onControl: (task: DownloadTask, action: "start_task" | "pause_task" | "resume_task") => void; onDelete: (task: DownloadTask) => void; onOpenFolder: () => void }) {
  const progress = progressOf(task);
  const canStart = ["waiting", "failed", "cancelled"].includes(task.status);
  return <article className={`task-card ${selected ? "selected" : ""}`} onClick={onSelect}>
    <div className="file-icon"><HardDriveDownload size={22} /></div>
    <div className="task-main"><div className="task-title-row"><div className="task-name-wrap"><h3 title={task.file_name}>{task.file_name}</h3><span className={`status-label ${task.status}`}><span />{statusLabels[task.status] ?? task.status}</span></div><div className="task-actions" onClick={(event) => event.stopPropagation()}>{canStart && <button title="开始" disabled={pending} onClick={() => onControl(task, "start_task")}>{pending ? <LoaderCircle className="spin" size={16} /> : <Play size={16} />}</button>}{task.status === "downloading" && <button title="暂停" disabled={pending} onClick={() => onControl(task, "pause_task")}>{pending ? <LoaderCircle className="spin" size={16} /> : <Pause size={16} />}</button>}{task.status === "paused" && <button title="继续" disabled={pending} onClick={() => onControl(task, "resume_task")}>{pending ? <LoaderCircle className="spin" size={17} /> : <CirclePlay size={17} />}</button>}<button title="删除任务" onClick={() => onDelete(task)}><Trash2 size={16} /></button><button title="打开文件夹" onClick={onOpenFolder}><FolderOpen size={16} /></button><button title="更多"><MoreHorizontal size={17} /></button></div></div>
      <div className="task-meta"><span>{formatBytes(task.downloaded_bytes)} <i>/</i> {formatBytes(task.total_bytes)}</span><span className="meta-separator">·</span><span>{task.connections} 连接</span><span className="meta-separator">·</span><span title={task.save_dir}>{task.save_dir || "未设置目录"}</span></div>
      <div className="progress-row"><div className="progress-track"><div className={`progress-fill ${task.status}`} style={{ width: `${progress}%` }} /></div><strong>{progress}%</strong></div>
      <SegmentProgress task={task} />
      <div className="task-footer"><span>{formatSpeed(task.speed_bps)}</span><span>{task.status === "downloading" ? `剩余 ${formatEta(task.eta_seconds)}` : task.status === "completed" ? "文件已就绪" : task.error || "等待操作"}</span><span className="task-updated">{task.supports_range === false ? "单连接" : `${task.connections} 分段`}</span></div>
    </div>
  </article>;
}

function NewDownloadModal({ value, setValue, busy, onSubmit, onClose, onPaste, onBrowse }: { value: NewTaskForm; setValue: React.Dispatch<React.SetStateAction<NewTaskForm>>; busy: boolean; onSubmit: (event: FormEvent) => void; onClose: () => void; onPaste: () => void; onBrowse: () => void }) {
  return <div className="modal-backdrop" onMouseDown={(event) => event.target === event.currentTarget && onClose()}><form className="modal-card" onSubmit={onSubmit}><div className="modal-header"><div><span className="modal-kicker">新建任务</span><h2>添加下载地址</h2></div><button type="button" className="close-button" onClick={onClose}><X size={19} /></button></div><p className="modal-description">HaHaen-IDM 会先检查服务器能力，再自动选择分段或单连接模式。</p><label>下载地址 <span className="required">必填</span><div className="input-with-action"><Globe2 size={18} /><input autoFocus value={value.url} onChange={(event) => setValue((current) => ({ ...current, url: event.target.value }))} placeholder="https://example.com/file.zip" /><button type="button" onClick={onPaste} title="从剪贴板粘贴"><ClipboardPaste size={17} /></button></div></label><div className="form-grid"><label>文件名 <span className="optional">可留空自动识别</span><input value={value.fileName} onChange={(event) => setValue((current) => ({ ...current, fileName: event.target.value }))} placeholder="服务器文件名" /></label><label>并发连接 <span className="optional">自动或 1 - 32</span><select value={value.connections} onChange={(event) => setValue((current) => ({ ...current, connections: event.target.value === "auto" ? "auto" : Number(event.target.value) }))}><option value="auto">自动识别（推荐）</option>{Array.from({ length: 32 }, (_, index) => index + 1).map((count) => <option key={count} value={count}>{count} 个连接</option>)}</select></label></div><label>保存目录 <span className="required">必填</span><div className="input-with-action"><FolderOpen size={18} /><input value={value.saveDir} onChange={(event) => setValue((current) => ({ ...current, saveDir: event.target.value }))} placeholder="选择文件保存目录" /><button type="button" onClick={onBrowse}>浏览</button></div></label><div className="form-grid"><label>同名文件处理<select value={value.conflict} onChange={(event) => setValue((current) => ({ ...current, conflict: event.target.value }))}><option value="rename">自动重命名</option><option value="overwrite">覆盖原文件</option><option value="cancel">发现同名时取消</option></select></label><label className="checkbox-label"><input type="checkbox" checked={value.start} onChange={(event) => setValue((current) => ({ ...current, start: event.target.checked }))} /><span className="fake-checkbox"><Check size={13} /></span>立即开始</label></div><div className="modal-actions"><button type="button" className="secondary-button" onClick={onClose}>取消</button><button type="submit" className="primary-button" disabled={busy}>{busy ? <LoaderCircle className="spin" size={17} /> : <ArrowDownToLine size={17} />}检查并开始</button></div></form></div>;
}

function SettingsModal({ value, setValue, onClose, onSave, onBrowse }: { value: Settings; setValue: React.Dispatch<React.SetStateAction<Settings>>; onClose: () => void; onSave: () => void; onBrowse: () => void }) {
  const set = <K extends keyof Settings>(key: K, next: Settings[K]) => setValue((current) => ({ ...current, [key]: next }));
  return <div className="modal-backdrop" onMouseDown={(event) => event.target === event.currentTarget && onClose()}><div className="modal-card settings-modal"><div className="modal-header"><div><span className="modal-kicker">偏好设置</span><h2>设置 HaHaen-IDM</h2></div><button className="close-button" onClick={onClose}><X size={19} /></button></div><div className="settings-scroll"><div className="settings-group"><h3>下载设置</h3><label>默认下载目录<div className="input-with-action"><FolderOpen size={18} /><input value={value.default_download_dir} onChange={(event) => set("default_download_dir", event.target.value)} /><button type="button" onClick={onBrowse}>浏览</button></div></label><div className="form-grid"><label>默认并发连接<select value={value.default_connections === 0 ? "auto" : value.default_connections} onChange={(event) => set("default_connections", event.target.value === "auto" ? 0 : Math.max(1, Math.min(32, Number(event.target.value))))}><option value="auto">自动识别（推荐）</option>{Array.from({ length: 32 }, (_, index) => index + 1).map((count) => <option key={count} value={count}>{count} 个连接</option>)}</select></label><label>最大同时任务<input type="number" min="1" max="8" value={value.max_active_tasks} onChange={(event) => set("max_active_tasks", Math.max(1, Math.min(8, Number(event.target.value))))} /></label></div><Toggle label="新任务自动开始" checked={value.auto_start} onChange={(next) => set("auto_start", next)} /><Toggle label="下载完成后自动校验" checked={value.auto_verify} onChange={(next) => set("auto_verify", next)} /><Toggle label="完成后打开文件夹" checked={value.open_folder_after_download} onChange={(next) => set("open_folder_after_download", next)} /></div><div className="settings-group"><h3>网络设置</h3><div className="form-grid"><label>读取超时（秒）<input type="number" min="5" max="3600" value={value.timeout_seconds} onChange={(event) => set("timeout_seconds", Number(event.target.value))} /></label><label>失败重试次数<input type="number" min="0" max="10" value={value.retry_count} onChange={(event) => set("retry_count", Number(event.target.value))} /></label></div><p className="setting-note"><ShieldCheck size={15} />下载核心会在网络临时中断时保留已完成分段，并按设置自动重试。</p></div><div className="settings-group"><h3>外观</h3><div className="theme-options">{(["light", "dark", "system"] as const).map((theme) => <button key={theme} className={value.theme === theme ? "chosen" : ""} onClick={() => set("theme", theme)}>{theme === "light" ? "浅色主题" : theme === "dark" ? "深色主题" : "跟随系统"}{value.theme === theme && <Check size={15} />}</button>)}</div></div></div><div className="modal-actions"><button className="secondary-button" onClick={onClose}>取消</button><button className="primary-button" onClick={onSave}><Check size={17} />保存设置</button></div></div></div>;
}

function Toggle({ label, checked, onChange }: { label: string; checked: boolean; onChange: (value: boolean) => void }) {
  return <label className="toggle-row"><span>{label}</span><button type="button" className={`toggle ${checked ? "on" : ""}`} onClick={() => onChange(!checked)} aria-pressed={checked}><span /></button></label>;
}

function TaskDetail({ task, onClose, onOpenFile, onOpenFolder, onCopy }: { task: DownloadTask; onClose: () => void; onOpenFile: () => void; onOpenFolder: () => void; onCopy: () => void }) {
  return <div className="detail-drawer"><div className="drawer-header"><div><span>任务详情</span><h2>{task.file_name}</h2></div><button className="close-button" onClick={onClose}><X size={18} /></button></div><div className="drawer-progress"><div className="large-progress"><div style={{ width: `${progressOf(task)}%` }} /></div><div><strong>{progressOf(task)}%</strong><span>{statusLabels[task.status]}</span></div></div><div className="detail-stats"><div><span>已下载</span><strong>{formatBytes(task.downloaded_bytes)}</strong></div><div><span>文件大小</span><strong>{formatBytes(task.total_bytes)}</strong></div><div><span>当前速度</span><strong>{formatSpeed(task.speed_bps)}</strong></div><div><span>连接数量</span><strong>{task.connections}</strong></div></div><div className="detail-block"><span className="detail-label">保存位置</span><p>{task.save_dir}</p><button className="path-button" onClick={onOpenFolder}><FolderOpen size={15} />打开文件夹</button></div><div className="detail-block"><span className="detail-label">下载地址</span><p className="url-text">{task.url}</p><button className="path-button" onClick={onCopy}><Copy size={15} />复制地址</button></div>{task.status === "completed" && <button className="primary-button full-button" onClick={onOpenFile}><ExternalLink size={17} />打开文件</button>}<div className="drawer-note"><ShieldCheck size={16} /><span>任务状态实时保存到软件目录，移动整个文件夹后仍可继续使用。</span></div></div>;
}

export default App;
